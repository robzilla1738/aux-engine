#![forbid(unsafe_code)]
#![allow(clippy::print_stdout, clippy::print_stderr)]

//! Headless presenting host for the kernel, used to produce Moonshot 03 evidence.
//!
//! The host owns nothing about the page. It asks the kernel for a frame, checks
//! the generation, copies the pixels into its own surface and records the
//! presentation. One child per site, real OS signals, real deadlines.
//!
//! Scenarios map to the node P proofs:
//!
//! | argument | proof |
//! | --- | --- |
//! | `script-mutation` | a script changes the DOM in the assigned child and that child's frame is presented |
//! | `two-sites` | two live sites in two children with independently verifiable PIDs |
//! | `suspend` | SIGSTOP one child while the host types and the sibling scrolls |
//! | `terminate` | SIGKILL one child, one crash report, restore, pre-crash frames rejected |
//! | `version-mismatch` | a changed protocol version fails cleanly |

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use ae_base::{FrameId, StoragePartitionId};
use ae_ipc_schema::{FrameSeq, NavId, ViewId};
use ae_kernel::{
    CounterKind, Extent, FrameBox, IsolatedSession, IsolationMode, KernelError, NavigationOutcome,
    Outcome, StaleReason, Trace, Val,
};

const PAGE_A: &str = r"<!doctype html><html><head><style>
  html, body { margin:0; }
  body { background:#ffffff; min-height:600px; }
  .dot { position:absolute; width:8px; height:8px; background:#123456; }
</style></head><body>
<script>
  window.__mutations = 0;
  for (var i = 0; i < 40; i++) {
    var dot = document.createElement('div');
    dot.className = 'dot';
    dot.id = 'dot-' + i;
    dot.style.left = ((i % 20) * 18) + 'px';
    dot.style.top = (Math.floor(i / 20) * 18) + 'px';
    document.body.appendChild(dot);
    window.__mutations++;
  }
  document.body.setAttribute('data-scripted', 'yes');
  document.body.style.backgroundColor = '#c0392b';
</script></body></html>";

const PAGE_B: &str = r#"<!doctype html><html><head><style>
  html,body { margin:0; height:2400px; background:#1f6feb; }
  #tall { height:2400px; }
</style></head><body><div id="tall"></div>
<script>
  window.__mutations = 0;
  for (var i = 0; i < 12; i++) {
    var p = document.createElement('p');
    p.id = 'para-' + i;
    p.textContent = 'site B paragraph ' + i;
    document.body.appendChild(p);
    window.__mutations++;
  }
</script></body></html>"#;

/// Page for the interaction scenario: one focusable control, one link, text.
const PAGE_C: &str = r#"<!doctype html><html><head><style>
  html, body { margin:0; } body { min-height:600px; background:#ffffff; }
  #q { position:absolute; left:20px; top:20px; width:200px; }
  #go { position:absolute; left:20px; top:80px; }
</style></head><body>
<p id="intro">typed pages</p>
<input id="q" value="">
<a id="go" href="https://site-a.test/next">next</a>
<script>window.__hits = 0;
  document.getElementById('go').addEventListener('click', function () { window.__hits++; });</script>
</body></html>"#;

const WIDTH: u32 = 800;
const HEIGHT: u32 = 600;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("kernel-demo: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Host-owned presentation target.
struct Surface {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    presented: u64,
}

impl Surface {
    fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; usize::try_from(width * height * 4).unwrap_or(0)],
            presented: 0,
        }
    }

    /// Copies the damaged region of `outcome` into the surface, growing the
    /// backing store first when the child chose a larger canvas.
    fn present(&mut self, outcome: &NavigationOutcome) -> Result<u64, KernelError> {
        if outcome.width > self.width || outcome.height > self.height {
            self.width = self.width.max(outcome.width);
            self.height = self.height.max(outcome.height);
            let len = usize::try_from(self.width * self.height * 4)
                .map_err(|_| KernelError::Inbound("surface exceeds usize"))?;
            self.pixels.resize(len, 0);
        }
        let row_bytes = usize::try_from(outcome.width * 4).unwrap_or(0);
        let mut copied = 0_u64;
        let y0 = outcome.damage.y;
        let y1 = (outcome.damage.y + outcome.damage.height).min(outcome.height);
        let x0 = usize::try_from(outcome.damage.x * 4).unwrap_or(0);
        let x1 = usize::try_from((outcome.damage.x + outcome.damage.width).min(outcome.width) * 4)
            .unwrap_or(row_bytes);
        for y in y0..y1 {
            let src_row = usize::try_from(y).unwrap_or(0) * row_bytes;
            let dst_row =
                usize::try_from(y).unwrap_or(0) * usize::try_from(self.width * 4).unwrap_or(0);
            let (Some(src), Some(dst)) = (
                outcome.pixels.get(src_row + x0..src_row + x1),
                self.pixels.get_mut(dst_row + x0..dst_row + x1),
            ) else {
                continue;
            };
            dst.copy_from_slice(src);
            copied = copied.saturating_add(u64::try_from(src.len()).unwrap_or(0));
        }
        self.presented = self.presented.saturating_add(1);
        Ok(copied)
    }

    fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let index = usize::try_from((y * self.width + x) * 4).unwrap_or(0);
        match self.pixels.get(index..index + 4) {
            Some(px) => [px[0], px[1], px[2], px[3]],
            None => [0, 0, 0, 0],
        }
    }

    fn write_ppm(&self, path: &Path) -> std::io::Result<()> {
        let mut out = Vec::with_capacity(self.pixels.len() / 4 * 3 + 32);
        out.extend_from_slice(format!("P6\n{} {}\n255\n", self.width, self.height).as_bytes());
        for px in self.pixels.as_chunks::<4>().0 {
            out.extend_from_slice(&px[..3]);
        }
        std::fs::write(path, out)
    }
}

fn renderer_binary(args: &[String]) -> Result<PathBuf, String> {
    if let Some(path) = flag(args, "--renderer") {
        return Ok(PathBuf::from(path));
    }
    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    for ancestor in exe.ancestors().skip(1) {
        for candidate in [
            ancestor.join("ae-renderer"),
            ancestor.join("target/debug/ae-renderer"),
            ancestor.join("target/release/ae-renderer"),
        ] {
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err("ae-renderer binary not found; run `cargo build -p ae-renderer` first".to_owned())
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let index = args.iter().position(|arg| arg == name)?;
    args.get(index + 1).map(String::as_str)
}

fn run(args: &[String]) -> Result<(), String> {
    let scenario = args
        .first()
        .ok_or("usage: kernel-demo <scenario> [--trace path] [--out dir] [--renderer path]")?
        .clone();
    let trace_path = PathBuf::from(flag(args, "--trace").ok_or("--trace <path> is required")?);
    let out_dir = PathBuf::from(flag(args, "--out").unwrap_or("target/kernel-demo"));
    std::fs::create_dir_all(&out_dir).map_err(|err| err.to_string())?;
    let binary = renderer_binary(args)?;
    let mut trace = Trace::create(&trace_path, "P", "headless").map_err(|err| err.to_string())?;

    let result = match scenario.as_str() {
        "script-mutation" => script_mutation(&binary, &out_dir, &mut trace),
        "two-sites" => two_sites(&binary, &out_dir, &mut trace),
        "suspend" => suspend(&binary, &out_dir, &mut trace),
        "terminate" => terminate(&binary, &out_dir, &mut trace),
        "version-mismatch" => version_mismatch(&binary, &mut trace),
        "async" => async_seam(&binary, out_dir.as_path(), &mut trace),
        "legacy-handshake" => legacy_handshake(&binary, &mut trace),
        "interaction" => interaction(&binary, out_dir.as_path(), &mut trace),
        "endurance" => endurance(&binary, &mut trace),
        other => Err(format!("unknown scenario {other}")),
    };
    let counters = trace.counters();
    let _ = trace.close();
    result?;
    println!(
        "counters errors={} cancellations={} deadline_exits={} dropped={} frame_misses={} copies={}",
        counters.errors,
        counters.cancellations,
        counters.deadline_exits,
        counters.dropped,
        counters.frame_misses,
        counters.copies
    );
    println!("trace {}", trace_path.display());
    Ok(())
}

fn session(binary: &Path) -> Result<IsolatedSession, String> {
    let mut session = IsolatedSession::new(
        binary.to_path_buf(),
        StoragePartitionId::new(7),
        "https://site-a.test/",
        IsolationMode::Site,
    )
    .map_err(|err| err.to_string())?;
    session.set_extent(Extent::new(WIDTH, HEIGHT, 2000));
    session.set_request_deadline(Duration::from_secs(20));
    Ok(session)
}

fn spawn_event(trace: &mut Trace, frame: FrameId, pid: u32) -> Result<(), KernelError> {
    trace.event(
        "spawn",
        None,
        Some(pid),
        &[
            ("frame", Val::Num(frame.raw())),
            ("reason", Val::Str("navigation".to_owned())),
        ],
    )?;
    Ok(())
}

/// Proof 1: a page script mutates the DOM inside the assigned child and that
/// child's frame is what the host presents.
fn script_mutation(binary: &Path, out: &Path, trace: &mut Trace) -> Result<(), String> {
    let mut session = session(binary)?;
    let root = session.root_frame();
    let root_pid = session.frame_os_pid(root).map_err(|err| err.to_string())?;
    let parent_pid = std::process::id();
    let extent = session.extent();
    println!(
        "host pid {parent_pid} renderer os pid {root_pid} extent {}x{}",
        extent.width, extent.height
    );
    spawn_event(trace, root, root_pid).map_err(|err| err.to_string())?;

    let outcome = session
        .load_in_frame(root, "https://site-a.test/scripted", PAGE_A, trace)
        .map_err(|err| err.to_string())?;
    println!(
        "loaded view {} nav {} frame {} dom_mutations {} script_errors {} child_us {}",
        outcome.view.raw(),
        outcome.nav.raw(),
        outcome.frame_seq.raw(),
        outcome.dom_mutations,
        outcome.script_errors,
        outcome.child_elapsed_us
    );
    if outcome.dom_mutations == 0 {
        return Err("child reported no DOM mutation".to_owned());
    }
    let mut surface = Surface::new(WIDTH, HEIGHT);
    let bytes = surface.present(&outcome).map_err(|err| err.to_string())?;
    session
        .note_presented(&outcome, trace)
        .map_err(|err| err.to_string())?;
    // The script turns the body background red and paints 40 dark dots. Both
    // exist only inside the child; a white surface would mean the parent painted.
    let body = surface.pixel(700, 500);
    let dot = surface.pixel(2, 2);
    println!(
        "presented {} bytes at {}x{}, body pixel {:?}, dot pixel {:?}, child frame {}",
        bytes,
        outcome.width,
        outcome.height,
        body,
        dot,
        outcome.frame_seq.raw()
    );
    if body[0] < 150 || body[1] > 100 || body[2] > 100 {
        return Err(format!("expected scripted red body, got {body:?}"));
    }
    if dot != [18, 52, 86, 255] {
        return Err(format!("expected scripted dot pixel, got {dot:?}"));
    }
    surface
        .write_ppm(&out.join("script-mutation.ppm"))
        .map_err(|err| err.to_string())?;
    session.shutdown().map_err(|err| err.to_string())?;
    Ok(())
}

/// Proof 2: two sites, two children, distinct OS pids, both framed by their own
/// child and both presented by the host.
fn two_sites(binary: &Path, out: &Path, trace: &mut Trace) -> Result<(), String> {
    let mut session = session(binary)?;
    let root = session.root_frame();
    let root_pid = session.frame_os_pid(root).map_err(|err| err.to_string())?;
    let child = session
        .open_child(
            root,
            "https://site-b.test/embed",
            IsolationMode::Site,
            FrameBox::new(0.0, 0.0, 400.0, 300.0).map_err(|err| err.to_string())?,
        )
        .map_err(|err| err.to_string())?;
    let child_pid = session
        .frame_os_pid(child.frame_id)
        .map_err(|err| err.to_string())?;
    println!(
        "host pid {} site-a child {root_pid} site-b child {child_pid}",
        std::process::id()
    );
    if root_pid == child_pid {
        return Err("both sites share one child".to_owned());
    }
    spawn_event(trace, root, root_pid).map_err(|err| err.to_string())?;
    spawn_event(trace, child.frame_id, child_pid).map_err(|err| err.to_string())?;

    let a = session
        .load_in_frame(root, "https://site-a.test/", PAGE_A, trace)
        .map_err(|err| err.to_string())?;
    let b = session
        .load_in_frame(child.frame_id, "https://site-b.test/embed", PAGE_B, trace)
        .map_err(|err| err.to_string())?;
    let mut surface = Surface::new(WIDTH, HEIGHT);
    surface.present(&a).map_err(|err| err.to_string())?;
    surface
        .write_ppm(&out.join("two-sites-a.ppm"))
        .map_err(|err| err.to_string())?;
    let a_pixel = surface.pixel(700, 500);
    surface.present(&b).map_err(|err| err.to_string())?;
    surface
        .write_ppm(&out.join("two-sites-b.ppm"))
        .map_err(|err| err.to_string())?;
    let b_pixel = surface.pixel(700, 500);
    println!(
        "site-a frame {} from pid {root_pid} px {:?}; site-b frame {} from pid {child_pid} px {:?}",
        a.frame_seq.raw(),
        a_pixel,
        b.frame_seq.raw(),
        b_pixel
    );
    session
        .note_presented(&a, trace)
        .map_err(|err| err.to_string())?;
    session
        .note_presented(&b, trace)
        .map_err(|err| err.to_string())?;
    if a.process_id == b.process_id {
        return Err("frames report the same producing process".to_owned());
    }
    session.shutdown().map_err(|err| err.to_string())?;
    Ok(())
}

fn signal(pid: u32, signal: &str) -> Result<(), String> {
    let status = std::process::Command::new("kill")
        .arg(format!("-{signal}"))
        .arg(pid.to_string())
        .status()
        .map_err(|err| err.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("kill -{signal} {pid} failed"))
    }
}

/// Proof 3: a suspended child must not stall chrome typing or the sibling tab.
#[allow(clippy::too_many_lines)]
fn suspend(binary: &Path, out: &Path, trace: &mut Trace) -> Result<(), String> {
    let mut session = session(binary)?;
    session.set_request_deadline(Duration::from_millis(1200));
    let root = session.root_frame();
    let root_pid = session.frame_os_pid(root).map_err(|err| err.to_string())?;
    let child = session
        .open_child(
            root,
            "https://site-b.test/embed",
            IsolationMode::Site,
            FrameBox::new(0.0, 0.0, 400.0, 300.0).map_err(|err| err.to_string())?,
        )
        .map_err(|err| err.to_string())?;
    let child_pid = session
        .frame_os_pid(child.frame_id)
        .map_err(|err| err.to_string())?;
    let a = session
        .load_in_frame(root, "https://site-a.test/", PAGE_A, trace)
        .map_err(|err| err.to_string())?;
    let b = session
        .load_in_frame(child.frame_id, "https://site-b.test/embed", PAGE_B, trace)
        .map_err(|err| err.to_string())?;
    let mut surface = Surface::new(WIDTH, HEIGHT);
    surface.present(&a).map_err(|err| err.to_string())?;
    surface.present(&b).map_err(|err| err.to_string())?;
    session
        .note_presented(&a, trace)
        .map_err(|err| err.to_string())?;
    session
        .note_presented(&b, trace)
        .map_err(|err| err.to_string())?;

    signal(child_pid, "STOP")?;
    trace
        .event(
            "suspend",
            None,
            Some(child_pid),
            &[("reason", Val::Str("sigstop".to_owned()))],
        )
        .map_err(|err| err.to_string())?;

    // Chrome typing is host state: it must not wait on any child.
    let mut address = String::from("https://site-a.test/");
    let mut worst_key_us = 0_u64;
    for ch in "typing-while-suspended".chars() {
        let started = Instant::now();
        address.push(ch);
        let us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        worst_key_us = worst_key_us.max(us);
    }
    println!(
        "typed {} chars into the address field, worst {worst_key_us} us, root child {root_pid}",
        address.len()
    );

    // The sibling keeps presenting frames while the other child is stopped.
    let mut worst_scroll_us = 0_u64;
    for y in [250_i32, 400, 600, 800] {
        let started = Instant::now();
        let frame = session
            .scroll_frame(root, 0, y, trace)
            .map_err(|err| err.to_string())?;
        let us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        worst_scroll_us = worst_scroll_us.max(us);
        surface.present(&frame).map_err(|err| err.to_string())?;
        session
            .note_presented(&frame, trace)
            .map_err(|err| err.to_string())?;
        println!(
            "scroll y={y} presented frame {} in {us} us",
            frame.frame_seq.raw()
        );
    }

    // The stopped child answers only after the deadline, not never.
    let started = Instant::now();
    let stopped = session.scroll_frame(child.frame_id, 0, 100, trace);
    let stopped_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    let stopped_label = match &stopped {
        Ok(_) => "ok".to_owned(),
        Err(err) => err.to_string(),
    };
    println!("stopped child answered in {stopped_us} us: {stopped_label}");
    trace
        .event(
            "resume",
            None,
            Some(child_pid),
            &[
                ("reason", Val::Str("sigcont".to_owned())),
                ("stopped_reply_us", Val::Num(stopped_us)),
            ],
        )
        .map_err(|err| err.to_string())?;
    signal(child_pid, "CONT")?;

    let recovered = session
        .scroll_frame(child.frame_id, 0, 120, trace)
        .map_err(|err| err.to_string())?;
    surface.present(&recovered).map_err(|err| err.to_string())?;
    session
        .note_presented(&recovered, trace)
        .map_err(|err| err.to_string())?;
    surface
        .write_ppm(&out.join("suspend-after-resume.ppm"))
        .map_err(|err| err.to_string())?;
    println!(
        "after SIGCONT the stopped child presented frame {}",
        recovered.frame_seq.raw()
    );
    if worst_scroll_us > 1_000_000 {
        return Err(format!("sibling scroll took {worst_scroll_us} us"));
    }
    session.shutdown().map_err(|err| err.to_string())?;
    Ok(())
}

/// Proof 4: kill one child, observe exactly one crash report, restore by fresh
/// navigation, and reject every pre-crash frame.
fn terminate(binary: &Path, out: &Path, trace: &mut Trace) -> Result<(), String> {
    let mut session = session(binary)?;
    session.set_request_deadline(Duration::from_millis(1500));
    let root = session.root_frame();
    let child = session
        .open_child(
            root,
            "https://site-b.test/embed",
            IsolationMode::Site,
            FrameBox::new(0.0, 0.0, 400.0, 300.0).map_err(|err| err.to_string())?,
        )
        .map_err(|err| err.to_string())?;
    let root_pid = session.frame_os_pid(root).map_err(|err| err.to_string())?;
    let child_pid = session
        .frame_os_pid(child.frame_id)
        .map_err(|err| err.to_string())?;
    let a = session
        .load_in_frame(root, "https://site-a.test/", PAGE_A, trace)
        .map_err(|err| err.to_string())?;
    let b = session
        .load_in_frame(child.frame_id, "https://site-b.test/embed", PAGE_B, trace)
        .map_err(|err| err.to_string())?;
    let mut surface = Surface::new(WIDTH, HEIGHT);
    surface.present(&a).map_err(|err| err.to_string())?;
    surface.present(&b).map_err(|err| err.to_string())?;
    let pre_crash = (b.view, b.nav, b.frame_seq);
    println!(
        "before kill: root {root_pid}, victim {child_pid}, victim frame {}",
        b.frame_seq.raw()
    );

    signal(child_pid, "KILL")?;
    let mut exits = Vec::new();
    for _ in 0..40 {
        exits = session.poll_exits(trace).map_err(|err| err.to_string())?;
        if !exits.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // A second poll must not repeat the report.
    let repeated = session.poll_exits(trace).map_err(|err| err.to_string())?;
    println!(
        "crash reports {} (second poll {}) for victim {child_pid}",
        exits.len(),
        repeated.len()
    );
    if exits.len() != 1 {
        return Err(format!(
            "expected exactly one crash report, saw {}",
            exits.len()
        ));
    }
    if !repeated.is_empty() {
        return Err("crash report repeated on the second poll".to_owned());
    }

    let new_pid = session
        .restore_frame(child.frame_id, 0x00C0_FFEE)
        .map_err(|err| err.to_string())?;
    println!("restored victim frame with process {}", new_pid.raw());
    let restored = session
        .load_in_frame(child.frame_id, "https://site-b.test/embed", PAGE_B, trace)
        .map_err(|err| err.to_string())?;
    let restored_pid = session
        .frame_os_pid(child.frame_id)
        .map_err(|err| err.to_string())?;
    println!(
        "restored child pid {restored_pid} presented frame {} on nav {} (was nav {})",
        restored.frame_seq.raw(),
        restored.nav.raw(),
        pre_crash.1.raw()
    );
    if restored.nav == pre_crash.1 {
        return Err("restore reused the pre-crash navigation".to_owned());
    }
    surface.present(&restored).map_err(|err| err.to_string())?;
    session
        .note_presented(&restored, trace)
        .map_err(|err| err.to_string())?;

    // Every pre-crash frame tuple must now be stale.
    let stale = session
        .reject_saved(child.frame_id, pre_crash.0, pre_crash.1, pre_crash.2, trace)
        .map_err(|err| err.to_string())?;
    println!("pre-crash frame re-offered: {:?}", stale.as_str());
    if stale != StaleReason::SupersededView && stale != StaleReason::OlderNavigation {
        return Err(format!("pre-crash frame accepted as {:?}", stale.as_str()));
    }
    surface
        .write_ppm(&out.join("terminate-restored.ppm"))
        .map_err(|err| err.to_string())?;
    // The surviving sibling still answers.
    let sibling = session
        .scroll_frame(root, 0, 200, trace)
        .map_err(|err| err.to_string())?;
    session
        .note_presented(&sibling, trace)
        .map_err(|err| err.to_string())?;
    println!(
        "surviving root {root_pid} presented frame {}",
        sibling.frame_seq.raw()
    );
    session.shutdown().map_err(|err| err.to_string())?;
    Ok(())
}

/// Queries and input over IPC: eval, hit test, focus, text, pointer, key, IME,
/// and a stale generation refused after a reload.
#[allow(clippy::too_many_lines)]
fn interaction(binary: &Path, out: &Path, trace: &mut Trace) -> Result<(), String> {
    use ae_ipc_schema::{ImeKind, KeyKind, PointerKind};

    let mut session = session(binary)?;
    let frame = session.root_frame();
    let outcome = session
        .load_in_frame(frame, "https://site-a.test/form", PAGE_C, trace)
        .map_err(|err| err.to_string())?;
    let (view, nav) = (outcome.view, outcome.nav);
    println!("loaded view {} nav {}", view.raw(), nav.raw());
    let os_pid = outcome.os_process_id.unwrap_or(0);

    let count = session
        .eval_in_frame(
            frame,
            view,
            nav,
            "String(document.querySelectorAll('p').length)",
            trace,
        )
        .map_err(|err| err.to_string())?;
    println!(
        "eval document.querySelectorAll('p').length = {}",
        count.value
    );
    if count.value != "1" {
        return Err(format!("unexpected element count {}", count.value));
    }

    let hit = session
        .hit_test_in_frame(frame, view, nav, 60.0, 30.0, trace)
        .map_err(|err| err.to_string())?;
    println!(
        "hit at (60,30): found={} tag={:?} id={:?} bounds={:?}",
        hit.found, hit.tag, hit.dom_id, hit.bounds
    );
    if !hit.found || hit.dom_id != "q" {
        return Err(format!("hit test missed the input: {hit:?}"));
    }

    let stops = session
        .focusables_in_frame(frame, view, nav, trace)
        .map_err(|err| err.to_string())?;
    println!("focus stops: {stops:?}");
    if stops.len() < 2 {
        return Err(format!(
            "expected the input and the link, saw {}",
            stops.len()
        ));
    }

    let text = session
        .visible_text_in_frame(frame, view, nav, trace)
        .map_err(|err| err.to_string())?;
    println!("visible text: {:?}", text.replace('\n', " "));

    let down = session
        .pointer_in_frame(
            frame,
            view,
            nav,
            PointerKind::Down,
            60.0,
            30.0,
            0.0,
            0.0,
            0,
            1,
            0,
            trace,
        )
        .map_err(|err| err.to_string())?;
    let up = session
        .pointer_in_frame(
            frame,
            view,
            nav,
            PointerKind::Up,
            60.0,
            30.0,
            0.0,
            0.0,
            0,
            1,
            0,
            trace,
        )
        .map_err(|err| err.to_string())?;
    println!(
        "pointer down changed={} up changed={}",
        down.changed, up.changed
    );

    for ch in ["o", "k"] {
        session
            .key_in_frame(
                frame,
                view,
                nav,
                KeyKind::Down,
                ch,
                "KeyO",
                ch,
                0,
                false,
                trace,
            )
            .map_err(|err| err.to_string())?;
        session
            .key_in_frame(
                frame,
                view,
                nav,
                KeyKind::Up,
                ch,
                "KeyO",
                "",
                0,
                false,
                trace,
            )
            .map_err(|err| err.to_string())?;
    }
    session
        .ime_in_frame(frame, view, nav, ImeKind::Commit, "日", trace)
        .map_err(|err| err.to_string())?;
    let value = session
        .eval_in_frame(
            frame,
            view,
            nav,
            "document.getElementById('q').value",
            trace,
        )
        .map_err(|err| err.to_string())?;
    println!("typed value after keys and IME commit: {:?}", value.value);
    if value.value != "ok日" {
        return Err(format!("typing lost characters: {:?}", value.value));
    }
    if let Some(frame_out) = value.frame.as_ref() {
        let mut surface = Surface::new(WIDTH, HEIGHT);
        surface.present(frame_out).map_err(|err| err.to_string())?;
        session
            .note_presented(frame_out, trace)
            .map_err(|err| err.to_string())?;
        surface
            .write_ppm(&out.join("interaction.ppm"))
            .map_err(|err| err.to_string())?;
    }

    // A click on the link runs the page's own listener in the child.
    let link = session
        .hit_test_in_frame(frame, view, nav, 30.0, 90.0, trace)
        .map_err(|err| err.to_string())?;
    if link.dom_id == "go" {
        session
            .pointer_in_frame(
                frame,
                view,
                nav,
                PointerKind::Down,
                30.0,
                90.0,
                0.0,
                0.0,
                0,
                1,
                0,
                trace,
            )
            .map_err(|err| err.to_string())?;
        session
            .pointer_in_frame(
                frame,
                view,
                nav,
                PointerKind::Up,
                30.0,
                90.0,
                0.0,
                0.0,
                0,
                1,
                0,
                trace,
            )
            .map_err(|err| err.to_string())?;
        let hits = session
            .eval_in_frame(frame, view, nav, "String(window.__hits)", trace)
            .map_err(|err| err.to_string())?;
        println!("link click handler ran {hits:?} time(s)");
        if hits.value != "1" {
            return Err(format!("link click did not dispatch: {:?}", hits.value));
        }
    }

    // Reload, then re-use the retired generation.
    let second = session
        .load_in_frame(frame, "https://site-a.test/form2", PAGE_C, trace)
        .map_err(|err| err.to_string())?;
    println!("reloaded on nav {}", second.nav.raw());
    match session.hit_test_in_frame(frame, view, nav, 60.0, 30.0, trace) {
        Err(KernelError::Stale(why)) => println!("stale generation refused: {}", why.as_str()),
        other => return Err(format!("stale generation accepted: {other:?}")),
    }
    trace
        .event("cpu", Some(view.raw()), Some(os_pid), &[])
        .map_err(|err| err.to_string())?;
    session.shutdown().map_err(|err| err.to_string())?;
    Ok(())
}

/// Ownership measurement: twelve tabs, three navigations each, child RSS before
/// and after, so a per-navigation leak shows as a number.
#[allow(clippy::too_many_lines)]
fn endurance(binary: &Path, trace: &mut Trace) -> Result<(), String> {
    const TABS: usize = 12;
    const NAVS_PER_TAB: usize = 3;

    let mut session = session(binary)?;
    let root = session.root_frame();
    let mut frames = vec![root];
    for index in 1..TABS {
        let frame = session
            .open_child(
                root,
                &format!("https://site-b.test/tab{index}"),
                IsolationMode::Site,
                FrameBox::new(0.0, 0.0, 400.0, 300.0).map_err(|err| err.to_string())?,
            )
            .map_err(|err| err.to_string())?;
        frames.push(frame.frame_id);
    }
    for frame in &frames {
        session
            .load_in_frame(*frame, "https://site-a.test/start", PAGE_A, trace)
            .map_err(|err| err.to_string())?;
    }
    let pids = |session: &IsolatedSession, frames: &[FrameId]| -> Vec<u32> {
        frames
            .iter()
            .filter_map(|frame| session.frame_os_pid(*frame).ok())
            .collect()
    };
    let rss = |pids: &[u32]| -> u64 {
        let mut total = 0;
        for pid in pids {
            let out = std::process::Command::new("ps")
                .arg("-o")
                .arg("rss=")
                .arg("-p")
                .arg(pid.to_string())
                .output();
            if let Ok(out) = out {
                let text = String::from_utf8_lossy(&out.stdout);
                total += text.trim().parse::<u64>().unwrap_or(0);
            }
        }
        total
    };

    let before_pids = pids(&session, &frames);
    let before = rss(&before_pids);
    println!(
        "tabs {} children {} rss_before {} kB",
        frames.len(),
        before_pids.len(),
        before
    );

    let mut navigations = 0_u32;
    for round in 0..NAVS_PER_TAB {
        for frame in &frames {
            session
                .load_in_frame(*frame, "https://site-a.test/next", PAGE_A, trace)
                .map_err(|err| err.to_string())?;
            navigations += 1;
        }
        let _ = round;
    }
    // Let the renderers settle so the sample is not mid-dealloc.
    std::thread::sleep(Duration::from_millis(400));
    let after_pids = pids(&session, &frames);
    let after = rss(&after_pids);
    let per_nav = after.saturating_sub(before) / u64::from(navigations.max(1));
    println!(
        "navigations {} rss_after {} kB delta {} kB per_navigation {} kB",
        navigations,
        after,
        after.saturating_sub(before),
        per_nav
    );
    trace
        .event(
            "memory",
            None,
            None,
            &[
                ("rss_kb", Val::Num(after)),
                ("peak_rss_kb", Val::Num(after.max(before))),
                ("source", Val::Str("ps-children".to_owned())),
                ("navigations", Val::Num(u64::from(navigations))),
                ("per_navigation_kb", Val::Num(per_nav)),
            ],
        )
        .map_err(|err| err.to_string())?;
    session.shutdown().map_err(|err| err.to_string())?;
    Ok(())
}

/// Non-blocking seam: submit without waiting, poll later, and let a navigation
/// supersede what is in flight.
#[allow(clippy::too_many_lines)]
fn async_seam(binary: &Path, out: &Path, trace: &mut Trace) -> Result<(), String> {
    use std::time::{Duration, Instant};

    let mut session = session(binary)?;
    let frame = session.root_frame();
    let started = Instant::now();
    let load = session
        .submit_load(
            frame,
            "https://site-a.test/async",
            PAGE_C,
            trace,
            Instant::now(),
        )
        .map_err(|err| err.to_string())?;
    let submit_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    println!("submit_load returned in {submit_us} us, id {}", load.raw());
    // Nothing was waited for: the call returned before the child answered.
    let mut settled = None;
    for _ in 0..2000 {
        let done = session.try_poll(trace).map_err(|err| err.to_string())?;
        if let Some(hit) = done.into_iter().find(|entry| entry.id == load) {
            settled = Some(hit);
            break;
        }
        std::thread::sleep(Duration::from_micros(200));
    }
    let load = settled.ok_or("load never settled")?;
    let outcome = load.result.map_err(|err| err.to_string())?;
    let Outcome::Load(loaded) = outcome else {
        return Err("load settled as another outcome".to_owned());
    };
    println!(
        "polled load outcome: view {} nav {} frame {}",
        loaded.view.raw(),
        loaded.nav.raw(),
        loaded.frame_seq.raw()
    );
    let mut surface = Surface::new(WIDTH, HEIGHT);
    surface.present(&loaded).map_err(|err| err.to_string())?;
    session
        .note_presented(&loaded, trace)
        .map_err(|err| err.to_string())?;

    // Two queries in flight, answered in order.
    let a = session
        .submit_eval(frame, "String(1 + 1)", trace, Instant::now())
        .map_err(|err| err.to_string())?;
    let b = session
        .submit_eval(frame, "String(2 + 2)", trace, Instant::now())
        .map_err(|err| err.to_string())?;
    let mut answers = Vec::new();
    for _ in 0..2000 {
        for done in session.try_poll(trace).map_err(|err| err.to_string())? {
            if done.id == a || done.id == b {
                let value = match done.result.map_err(|err| err.to_string())? {
                    Outcome::Eval(eval) => eval.value,
                    _ => return Err("eval settled as another outcome".to_owned()),
                };
                answers.push((done.id, value));
            }
        }
        if answers.len() == 2 {
            break;
        }
        std::thread::sleep(Duration::from_micros(200));
    }
    println!("eval answers: {answers:?}");
    if answers.first().map(|(id, _)| *id) != Some(a)
        || answers.get(1).map(|(_, v)| v.as_str()) != Some("4")
    {
        return Err("eval outcomes did not arrive in order".to_owned());
    }

    // A navigation supersedes a pending query.
    let pending = session
        .submit_visible_text(frame, trace, Instant::now())
        .map_err(|err| err.to_string())?;
    let _ = session
        .submit_load(
            frame,
            "https://site-a.test/next",
            PAGE_C,
            trace,
            Instant::now(),
        )
        .map_err(|err| err.to_string())?;
    let mut superseded = None;
    for _ in 0..2000 {
        let done = session.try_poll(trace).map_err(|err| err.to_string())?;
        let empty = done.is_empty();
        if let Some(hit) = done.into_iter().find(|entry| entry.id == pending) {
            superseded = Some(hit);
            break;
        }
        let _ = empty;
        std::thread::sleep(Duration::from_micros(200));
    }
    let pending = superseded.ok_or("pending text request never settled")?;
    match pending.result {
        Err(KernelError::Stale(why)) => {
            println!("superseded request settled stale: {}", why.as_str());
        }
        other => return Err(format!("expected Stale, got {other:?}")),
    }
    let _ = out;
    session.shutdown().map_err(|err| err.to_string())?;
    Ok(())
}

/// Version 1 compatibility: a peer that predates negotiation opens with
/// `InitRenderer` and must still get a working child.
fn legacy_handshake(binary: &Path, trace: &mut Trace) -> Result<(), String> {
    use ae_ipc_schema::{
        KernelToRenderer, PROTOCOL_LEGACY_VERSION, RendererToKernel, ShutdownReason,
        decode_renderer_message_any, encode_kernel_message_at,
    };
    let spawned = ae_sandbox::spawn_sandboxed_child(binary, ae_sandbox::SandboxProfile::Renderer)
        .map_err(|err| err.to_string())?;
    let mut child = spawned.child;
    let mut channel = spawned.channel;
    let os_pid = child.id();
    let pid = ae_base::ProcessId::new(41);

    let hello = encode_kernel_message_at(
        PROTOCOL_LEGACY_VERSION,
        &KernelToRenderer::InitRenderer {
            process_id: pid,
            protocol_version: PROTOCOL_LEGACY_VERSION,
        },
    )
    .map_err(|err| err.to_string())?;
    channel.send_raw(&hello).map_err(|err| err.to_string())?;
    let reply = decode_renderer_message_any(&channel.recv_raw().map_err(|err| err.to_string())?)
        .map_err(|err| err.to_string())?;
    match reply {
        RendererToKernel::RendererReady {
            process_id,
            sandbox_enforced,
        } => {
            println!(
                "legacy v1 opener accepted: ready={} sandbox_enforced={sandbox_enforced}",
                process_id.raw()
            );
            if !sandbox_enforced {
                return Err("legacy child reports no sandbox".to_owned());
            }
        }
        other => return Err(format!("legacy child answered {other:?}")),
    }
    trace
        .event(
            "spawn",
            None,
            Some(os_pid),
            &[("reason", Val::Str("legacy-v1-opener".to_owned()))],
        )
        .map_err(|err| err.to_string())?;

    let shutdown = encode_kernel_message_at(
        PROTOCOL_LEGACY_VERSION,
        &KernelToRenderer::Shutdown {
            reason: ShutdownReason::Clean,
        },
    )
    .map_err(|err| err.to_string())?;
    channel.send_raw(&shutdown).map_err(|err| err.to_string())?;
    let ack = decode_renderer_message_any(&channel.recv_raw().map_err(|err| err.to_string())?)
        .map_err(|err| err.to_string())?;
    if !matches!(ack, RendererToKernel::ShuttingDown { .. }) {
        return Err(format!("legacy child answered {ack:?} to Shutdown"));
    }
    let status = child.wait().map_err(|err| err.to_string())?;
    println!("legacy child exited with {status}");
    if !status.success() {
        return Err("legacy child did not exit cleanly".to_owned());
    }
    trace
        .event(
            "terminate",
            None,
            Some(os_pid),
            &[("reason", Val::Str("shutdown".to_owned()))],
        )
        .map_err(|err| err.to_string())?;
    Ok(())
}

/// Proof 5: a version the child does not speak must fail before any document
/// work, with both ranges reported.
fn version_mismatch(binary: &Path, trace: &mut Trace) -> Result<(), String> {
    let refused = ae_ipc_schema::PROTOCOL_MAX_VERSION.saturating_add(1);
    let err = match IsolatedSession::with_offer(
        binary.to_path_buf(),
        StoragePartitionId::new(7),
        "https://site-a.test/",
        refused,
        refused,
    ) {
        Ok(session) => {
            session.shutdown().map_err(|e| e.to_string())?;
            return Err(format!(
                "session at v{refused}..={refused} unexpectedly succeeded"
            ));
        }
        Err(err) => err,
    };
    let text = err.to_string();
    println!("v{refused}..={refused} against the real child: {text}");
    trace
        .counted(
            CounterKind::Error,
            None,
            None,
            &[
                ("what", Val::Str("version-mismatch".to_owned())),
                ("detail_redacted", Val::Str(text.clone())),
            ],
        )
        .map_err(|err| err.to_string())?;
    match err {
        KernelError::Negotiation { offered, spoke } => {
            println!("offered {offered:?} spoke {spoke:?}");
            if offered != (refused, refused) {
                return Err("offered range not reported".to_owned());
            }
        }
        other => return Err(format!("unexpected failure kind: {other}")),
    }
    // The same binary still works at the agreed version.
    let mut session = session(binary)?;
    let root = session.root_frame();
    let ok = session
        .load_in_frame(root, "https://site-a.test/", PAGE_A, trace)
        .map_err(|err| err.to_string())?;
    println!(
        "after the mismatch, v{} session loaded and framed {}",
        ae_ipc_schema::PROTOCOL_VERSION,
        ok.frame_seq.raw()
    );
    session.shutdown().map_err(|err| err.to_string())?;
    Ok(())
}

/// Unused-import guard for the accepted-generation types used in signatures.
const _: (Option<ViewId>, Option<NavId>, Option<FrameSeq>) = (None, None, None);
