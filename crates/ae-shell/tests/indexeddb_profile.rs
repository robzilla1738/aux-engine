#![forbid(unsafe_code)]
//! `IndexedDB` in the multi-process shell: a page in a sandboxed renderer
//! child reaches the browser's database server, which outlives the document.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ae_base::StoragePartitionId;
use ae_embed::sdk::HostSurface;
use ae_kernel::BrowserKernel;
use ae_kernel::IdbLimits;
use ae_shell::{InteractiveBrowser, ProcessLauncher, locate_renderer_binary};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const URL: &str = "https://storage.example/app";
const HTML: &str = "<!doctype html><title>idb</title><body>page";

/// Opens the database, stores one record and reports `stored` or the error.
const WRITE: &str = "window.__r='pending';\
    var r=indexedDB.open('db',1);\
    r.onupgradeneeded=function(){r.result.createObjectStore('s')};\
    r.onerror=function(){window.__r='error '+r.error.name};\
    r.onsuccess=function(){var db=r.result;var t=db.transaction('s','readwrite');\
    t.objectStore('s').put('kept',1);\
    t.onabort=function(){window.__r='aborted'};\
    t.oncomplete=function(){db.close();window.__r='stored'}};'started'";

/// Reports whether the database had to be created, and the record.
const READ: &str = "window.__r='pending';var made=false;\
    var r=indexedDB.open('db',1);\
    r.onupgradeneeded=function(){made=true;r.result.createObjectStore('s')};\
    r.onerror=function(){window.__r='error '+r.error.name};\
    r.onsuccess=function(){var db=r.result;var g=db.transaction('s').objectStore('s').get(1);\
    g.onsuccess=function(){db.close();window.__r=(made?'created':'existing')+' '+g.result}};'started'";

/// A profile directory, removed when the test ends.
struct Profile(std::path::PathBuf);

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type Browser = (Arc<Mutex<BrowserKernel>>, InteractiveBrowser);

/// A browser keeping its databases under `profile`, with one tab.
fn browser_on(
    profile: &Profile,
    launcher: &ProcessLauncher,
) -> Result<Browser, Box<dyn std::error::Error>> {
    let ProcessLauncher::SandboxedRenderer(bin) = launcher;
    let mut kernel = BrowserKernel::new(bin.clone());
    kernel.use_profile(
        &ae_embed::storage_process_binary()?,
        &profile.0,
        ae_runtime::DEFAULT_STORAGE_QUOTA,
        ae_runtime::WEB_STORAGE_BOTTLE_QUOTA,
    )?;
    let kernel = Arc::new(Mutex::new(kernel));
    let browser = open(&kernel, launcher)?;
    Ok((kernel, browser))
}

fn open(
    kernel: &Arc<Mutex<BrowserKernel>>,
    launcher: &ProcessLauncher,
) -> Result<InteractiveBrowser, Box<dyn std::error::Error>> {
    Ok(InteractiveBrowser::open_with_kernel(
        HostSurface::MacOS { layer_id: 1 },
        launcher.clone(),
        Arc::clone(kernel),
        StoragePartitionId::new(1),
        URL,
        HTML,
        None,
    )?)
}

/// Runs `script` in the child and ticks its event loop until the page has an
/// answer.
fn run(
    browser: &mut InteractiveBrowser,
    script: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let root = browser.root_frame();
    assert_eq!(browser.evaluate_in_frame(root, script)?, "started");
    let started = Instant::now();
    let mut now_ms = 0;
    loop {
        now_ms += 16;
        browser.tick(now_ms)?;
        let answer = browser.evaluate_in_frame(root, "String(window.__r)")?;
        if answer != "pending" {
            return Ok(answer);
        }
        if started.elapsed() > Duration::from_secs(20) {
            return Err("the page never heard back from the database".into());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_database_written_in_a_renderer_survives_a_reload() -> TestResult {
    let launcher = ProcessLauncher::SandboxedRenderer(locate_renderer_binary()?);
    let ProcessLauncher::SandboxedRenderer(bin) = &launcher;
    let kernel = Arc::new(Mutex::new(BrowserKernel::new(bin.clone())));
    let mut browser = open(&kernel, &launcher)?;
    assert_eq!(run(&mut browser, WRITE)?, "stored");
    browser.navigate_root(URL, HTML)?;
    assert_eq!(run(&mut browser, READ)?, "existing kept");
    Ok(())
}

#[test]
fn a_database_written_in_a_renderer_survives_a_browser_restart() -> TestResult {
    let launcher = ProcessLauncher::SandboxedRenderer(locate_renderer_binary()?);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let profile =
        Profile(std::env::temp_dir().join(format!("ae-shell-idb-{}-{nanos}", std::process::id())));
    let (kernel, mut browser) = browser_on(&profile, &launcher)?;
    assert_eq!(run(&mut browser, WRITE)?, "stored");
    browser.navigate_root(URL, HTML)?;
    assert_eq!(run(&mut browser, READ)?, "existing kept");
    browser.shutdown()?;
    drop(kernel);

    let (_kernel, mut browser) = browser_on(&profile, &launcher)?;
    assert_eq!(run(&mut browser, READ)?, "existing kept");
    Ok(())
}

/// Writes `count` one-mebibyte records in one transaction and reports how it
/// ended, then checks that what was held is free again.
const BULK: &str = "window.__r='pending';\
    var r=indexedDB.open('bulk',1);\
    r.onupgradeneeded=function(){r.result.createObjectStore('s')};\
    r.onsuccess=function(){var db=r.result,value='x'.repeat(524288),runs=[];\
    function write(count,done){var t=db.transaction('s','readwrite'),s=t.objectStore('s');\
    for(var i=0;i<count;i++)s.put(value,i);\
    t.oncomplete=function(){done('complete')};t.onabort=function(){done(t.error.name)}}\
    write(8,function(a){write(2,function(b){write(2,function(c){write(2,function(d){\
    var t=db.transaction('s'),s=t.objectStore('s'),read=0;\
    for(var i=0;i<8;i++)s.get(i%2).onsuccess=function(e){read+=e.target.result.length};\
    t.oncomplete=function(){db.close();window.__r=[a,b,c,d,read].join(' ')}})})})})};'started'";

#[test]
fn a_renderer_cannot_make_the_database_server_hold_more_than_its_share() -> TestResult {
    let launcher = ProcessLauncher::SandboxedRenderer(locate_renderer_binary()?);
    let ProcessLauncher::SandboxedRenderer(bin) = &launcher;
    let mut kernel = BrowserKernel::new(bin.clone());
    kernel.limit_databases(IdbLimits {
        held_bytes: 4 * 1024 * 1024,
        handles: 64,
        result_backlog: 1024 * 1024,
    });
    let kernel = Arc::new(Mutex::new(kernel));
    let mut browser = open(&kernel, &launcher)?;
    // One transaction over the share is refused. Several under it, and more
    // results than are held at once, are not.
    assert_eq!(
        run(&mut browser, BULK)?,
        "QuotaExceededError complete complete complete 4194304"
    );
    Ok(())
}
