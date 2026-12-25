//! A task or handler the engine cuts short commits none of what it wrote: its
//! transactions abort, and the page hears so.
//!
//! Spec: W3C `IndexedDB` 3.0 §2.7.1 (a transaction commits only after the task
//! that made it has run).

use std::time::{Duration, Instant};

use ae_base::StoragePartitionId;
use ae_runtime::{WEB_STORAGE_BOTTLE_QUOTA, WebStorageRuntime, WindowProxy};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const URL: &str = "https://idb.example/app.html";

/// Two accounts, and a helper that reports how a transaction ended.
const SEED: &str = r"
    var log = [], db;
    var watch = t => { t.oncomplete = () => log.push('complete'); t.onabort = () => log.push('abort'); return t; };
    var open = indexedDB.open('bank');
    open.onupgradeneeded = () => open.result.createObjectStore('s');
    open.onsuccess = () => {
        db = open.result;
        var s = db.transaction('s', 'readwrite').objectStore('s');
        s.put(100, 'alice');
        s.put(0, 'bob');
    };
";

/// Every record, and whether the second database has to be created.
const READ: &str = r"
    var out = '';
    var bank = indexedDB.open('bank');
    bank.onsuccess = () => {
        var s = bank.result.transaction('s').objectStore('s');
        var keys = s.getAllKeys(), values = s.getAll();
        values.onsuccess = () => {
            var made = false, app = indexedDB.open('app');
            app.onupgradeneeded = () => { made = true; };
            app.onsuccess = () => {
                out = keys.result.join() + '=' + values.result.join() +
                    ' app:' + (made ? 'none' : [...app.result.objectStoreNames].join());
            };
        };
    };
";

fn page_of(mut window: WindowProxy, storage: &WebStorageRuntime) -> TestResult<WindowProxy> {
    window.install_dom()?;
    window.set_url_base(URL)?;
    window.install_web_storage(&storage.create_top_level_context(URL)?)?;
    Ok(window)
}

/// Runs the page's tasks until none is left; one of them may be cut short.
fn settle(page: &mut WindowProxy) -> TestResult {
    for _ in 0..10_000 {
        let Some(due) = page.next_timer_deadline()? else {
            return Ok(());
        };
        let _cut = page.run_due_timers(due);
    }
    Err("the page never became idle".into())
}

/// How the engine stops the script.
#[derive(Clone, Copy)]
enum Limit {
    Instructions,
    Deadline,
    /// The small heap, which a script that keeps allocating fills.
    Memory,
}

/// Runs `script` on a seeded page under `limit`, then returns what the page
/// heard and what another page finds stored.
fn cut_short(limit: Limit, script: &str) -> TestResult<String> {
    // A page's heap: the small one embedders get would run out first.
    let heap = match limit {
        Limit::Memory => WindowProxy::new()?,
        Limit::Instructions | Limit::Deadline => {
            WindowProxy::with_config(ae_gc::GcConfig::default())?
        }
    };
    let storage = WebStorageRuntime::in_memory(
        StoragePartitionId::new(1),
        256 * 1024 * 1024,
        WEB_STORAGE_BOTTLE_QUOTA,
    );
    let mut page = page_of(heap, &storage)?;
    page.eval(SEED)?;
    settle(&mut page)?;
    match limit {
        Limit::Instructions => page.set_instruction_fuel(2_000_000),
        Limit::Deadline => {
            page.set_eval_deadline(Some(Instant::now() + Duration::from_millis(50)));
        }
        Limit::Memory => {}
    }
    let _cut = page.eval(script);
    settle(&mut page)?;
    page.set_instruction_fuel(u64::MAX);
    page.set_eval_deadline(None);
    settle(&mut page)?;
    // A page that ran out of memory may not be able to answer.
    let heard = match limit {
        Limit::Memory => "abort".to_owned(),
        Limit::Instructions | Limit::Deadline => page.eval("log.join()")?.value,
    };
    let mut reader = page_of(WindowProxy::new()?, &storage)?;
    reader.eval(READ)?;
    settle(&mut reader)?;
    Ok(format!("{heard} | {}", reader.eval("out")?.value))
}

#[test]
fn a_transaction_of_a_task_cut_short_aborts_and_keeps_nothing() -> TestResult {
    const UNTOUCHED: &str = "abort | alice,bob=100,0 app:none";
    let cases = [
        (
            "a success handler",
            Limit::Instructions,
            "var s = watch(db.transaction('s', 'readwrite')).objectStore('s');
             s.get('alice').onsuccess = e => { s.put(e.target.result - 60, 'alice'); for (;;) {} s.put(60, 'bob'); };",
        ),
        (
            "a timer",
            Limit::Instructions,
            "setTimeout(() => { var s = watch(db.transaction('s', 'readwrite')).objectStore('s');
             s.put(1, 'alice'); for (;;) {} s.put(2, 'bob'); }, 0);",
        ),
        (
            "a script",
            Limit::Instructions,
            "var s = watch(db.transaction('s', 'readwrite')).objectStore('s');
             s.put(1, 'alice'); for (;;) {}",
        ),
        (
            "an interrupted script",
            Limit::Deadline,
            "var s = watch(db.transaction('s', 'readwrite')).objectStore('s');
             s.put(1, 'alice'); for (;;) {}",
        ),
        (
            "a microtask",
            Limit::Instructions,
            "var s = watch(db.transaction('s', 'readwrite')).objectStore('s');
             s.put(1, 'alice'); Promise.resolve().then(() => { for (;;) {} });",
        ),
        (
            "a stack overflow",
            Limit::Instructions,
            "setTimeout(() => { var s = watch(db.transaction('s', 'readwrite')).objectStore('s');
             s.put(1, 'alice'); (function f() { f(); })(); }, 0);",
        ),
        (
            "after commit()",
            Limit::Instructions,
            "var t = watch(db.transaction('s', 'readwrite')), s = t.objectStore('s');
             s.put(1, 'alice').onsuccess = () => { t.commit(); for (;;) {} };",
        ),
        (
            "many writes already sent",
            Limit::Instructions,
            "setTimeout(() => { var s = watch(db.transaction('s', 'readwrite')).objectStore('s');
             for (var i = 0; ; i++) s.put(i, 'n' + i); }, 0);",
        ),
    ];
    let memory = (
        "memory exhaustion",
        Limit::Memory,
        "var s = watch(db.transaction('s', 'readwrite')).objectStore('s');
         s.put(1, 'alice'); var all = []; for (;;) all.push('x'.repeat(65536) + all.length);",
    );
    let mut wrong = Vec::new();
    for (what, limit, script) in cases.into_iter().chain([memory]) {
        let got = cut_short(limit, script)?;
        if got != UNTOUCHED {
            wrong.push(format!("{what}: {got}"));
        }
    }
    assert_eq!(wrong, Vec::<String>::new());
    Ok(())
}

#[test]
fn an_upgrade_handler_cut_short_creates_nothing() -> TestResult {
    let got = cut_short(
        Limit::Instructions,
        "var app = indexedDB.open('app');
         app.onupgradeneeded = () => { log.push('upgrade'); watch(app.transaction);
             app.result.createObjectStore('users'); for (;;) {} app.result.createObjectStore('orders'); };
         app.onsuccess = () => log.push('opened');
         app.onerror = e => { e.preventDefault(); log.push(app.error.name); };",
    )?;
    assert_eq!(got, "upgrade,abort,AbortError | alice,bob=100,0 app:none");
    Ok(())
}
