//! End-to-end W3C `IndexedDB` 3.0 JavaScript runtime tests over `WindowProxy`.

use ae_base::StoragePartitionId;
use ae_runtime::{WEB_STORAGE_BOTTLE_QUOTA, WebStorageRuntime, WindowProxy};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const URL: &str = "https://idb.example/app.html";

fn storage() -> WebStorageRuntime {
    WebStorageRuntime::in_memory(
        StoragePartitionId::new(1),
        256 * 1024 * 1024,
        WEB_STORAGE_BOTTLE_QUOTA,
    )
}

/// A document of [`URL`] with storage installed as an embedder installs it.
fn page_of(storage: &WebStorageRuntime) -> TestResult<WindowProxy> {
    install(WindowProxy::new()?, storage)
}

fn install(mut window: WindowProxy, storage: &WebStorageRuntime) -> TestResult<WindowProxy> {
    window.install_dom()?;
    window.set_url_base(URL)?;
    let context = storage.create_top_level_context(URL)?;
    window.install_web_storage(&context)?;
    Ok(window)
}

fn idb_page() -> TestResult<WindowProxy> {
    page_of(&storage())
}

/// Runs the page's tasks until none is left.
fn settle(page: &mut WindowProxy) -> TestResult {
    for _ in 0..100_000 {
        let Some(due) = page.next_timer_deadline()? else {
            return Ok(());
        };
        page.run_due_timers(due)?;
    }
    Err("the page never became idle".into())
}

/// Opens, upgrades, reads through indexes and cursors, rolls back, and deletes.
const LIFECYCLE: &str = r#"
        var log = [];
        var cmpOk = (
            indexedDB.cmp(1, new Date(0)) === -1 &&
            indexedDB.cmp(new Date(0), "a") === -1 &&
            indexedDB.cmp("a", new Uint8Array([1])) === -1 &&
            indexedDB.cmp(new Uint8Array([1]), [1]) === -1 &&
            indexedDB.cmp([1, "x"], [1, "x"]) === 0
        );
        var range = IDBKeyRange.bound(2, 5, false, true);
        var rangeOk = (
            range.includes(2) === true &&
            range.includes(4) === true &&
            range.includes(5) === false &&
            IDBKeyRange.only("k").includes("k") === true
        );
        log.push("globals:" + (
            window.indexedDB instanceof IDBFactory &&
            typeof IDBDatabase === "function" &&
            typeof IDBTransaction === "function" &&
            typeof IDBObjectStore === "function" &&
            typeof IDBIndex === "function" &&
            typeof IDBCursor === "function" &&
            typeof IDBCursorWithValue === "function" &&
            typeof IDBRequest === "function" &&
            typeof IDBOpenDBRequest === "function" &&
            typeof IDBVersionChangeEvent === "function"
        ));
        log.push("cmp:" + cmpOk + ":range:" + rangeOk);

        var openReq = indexedDB.open("shop", 1);
        log.push("openReady:" + openReq.readyState);
        openReq.onupgradeneeded = function (e) {
            log.push("upgrade:" + e.oldVersion + "->" + e.newVersion + ":" + (e instanceof IDBVersionChangeEvent));
            var db = openReq.result;
            var store = db.createObjectStore("items", { keyPath: "id", autoIncrement: true });
            store.createIndex("bySku", "sku", { unique: true });
            store.createIndex("byTag", "tags", { multiEntry: true });
            store.add({ sku: "A1", name: "alpha", tags: ["x", "y"] });
            store.add({ sku: "B2", name: "beta", tags: ["y", "z"] });
        };
        openReq.onsuccess = function () {
            var db = openReq.result;
            log.push("openDone:" + db.name + ":" + db.version + ":" + db.objectStoreNames.contains("items"));

            // Duplicate unique key with preventDefault keeps transaction alive.
            var rw = db.transaction(["items"], "readwrite", { durability: "relaxed" });
            log.push("durability:" + rw.durability + ":mode:" + rw.mode);
            var st = rw.objectStore("items");
            var dup = st.add({ sku: "A1", name: "dup", tags: [] });
            dup.onerror = function (ev) {
                log.push("dupErr:" + dup.error.name);
                ev.preventDefault();
            };
            var p3 = st.put({ sku: "C3", name: "gamma", tags: ["z"] });
            p3.onsuccess = function () {
                log.push("put3Key:" + p3.result);
            };
            var gIdx = st.index("byTag").getAll("y");
            gIdx.onsuccess = function () {
                log.push("byTagY:" + gIdx.result.map(function (r) { return r.sku; }).join(","));
            };
            var cnt = st.count();
            cnt.onsuccess = function () {
                log.push("count:" + cnt.result);
            };
            var keys = [];
            var curReq = st.openCursor(IDBKeyRange.lowerBound(1));
            curReq.onsuccess = function () {
                var c = curReq.result;
                if (c) {
                    keys.push(c.key + ":" + c.value.sku);
                    c.continue();
                } else {
                    log.push("cursor:" + keys.join("|"));
                }
            };
            rw.oncomplete = function () {
                log.push("rwComplete");
                // Explicit abort rolls back writes.
                var bad = db.transaction("items", "readwrite");
                bad.objectStore("items").put({ sku: "D4", name: "delta", tags: [] });
                bad.onabort = function () {
                    log.push("aborted");
                    var ro = db.transaction("items", "readonly");
                    var c2 = ro.objectStore("items").count();
                    c2.onsuccess = function () {
                        log.push("afterAbortCount:" + c2.result);
                    };
                    ro.oncomplete = function () {
                        db.close();
                        var del = indexedDB.deleteDatabase("shop");
                        del.onsuccess = function () {
                            log.push("deleted");
                        };
                    };
                };
                bad.abort();
            };
        };
        "#;

#[test]
fn indexed_db_full_lifecycle_indexes_cursors_and_rollback() -> TestResult {
    let mut page = idb_page()?;
    page.eval(LIFECYCLE)?;
    settle(&mut page)?;
    let out = page.eval("log.join(';')")?.value;
    assert_eq!(
        out,
        "globals:true;cmp:true:range:true;openReady:pending;upgrade:0->1:true;openDone:shop:1:true;durability:relaxed:mode:readwrite;dupErr:ConstraintError;put3Key:3;byTagY:A1,B2;count:3;cursor:1:A1|2:B2|3:C3;rwComplete;aborted;afterAbortCount:3;deleted"
    );
    Ok(())
}

#[test]
fn stored_strings_keep_lone_surrogates() -> TestResult {
    let mut page = idb_page()?;
    page.eval(
        "var got; var open = indexedDB.open('u'); \
         open.onupgradeneeded = () => open.result.createObjectStore('s', {keyPath: 'k'}); \
         open.onsuccess = () => { var t = open.result.transaction('s', 'readwrite'); \
           var s = t.objectStore('s'); s.put({k: 'a\\uD800', v: ['\\uDC00z']}); \
           s.get('a\\uD800').onsuccess = e => { var r = e.target.result; \
             got = [r.k.charCodeAt(1), r.v[0].charCodeAt(0), r.v[0].length].join(); }; };",
    )?;
    settle(&mut page)?;
    assert_eq!(page.eval("got")?.value, "55296,56320,2");
    Ok(())
}

/// Stores values that are not plain objects under generated in-line keys, then
/// reads them back by key and through an index on the key path.
const GENERATED_KEYS: &str = r"
    var log = [], sources;
    var open = indexedDB.open('keys');
    open.onupgradeneeded = () => {
        open.result.createObjectStore('s', {keyPath: 'id', autoIncrement: true})
            .createIndex('byId', 'id');
        open.result.createObjectStore('deep', {keyPath: 'a.b.id', autoIncrement: true});
    };
    open.onsuccess = () => {
        var bytes = new Uint8Array([5, 6, 7]);
        var shared = new ArrayBuffer(2);
        var list = [1, 2];
        sources = [new Blob(['hello'], {type: 'text/plain'}),
            new File(['abc'], 'a.txt', {type: 't/x'}), bytes, list, new Date(0),
            {view: new Uint8Array(shared), a: 1}];
        var db = open.result, t = db.transaction(['s', 'deep'], 'readwrite');
        var store = t.objectStore('s');
        for (var value of sources) store.put(value).onsuccess = e => log.push('key' + e.target.result);
        t.objectStore('deep').put({a: new Blob(['x'])});
        try { store.put('text'); } catch (e) { log.push(e.name); }
        t.onabort = () => log.push('abort ' + (t.error && t.error.name));
        t.oncomplete = () => {
            log.push('source' + bytes.id + list.id);
            var all = db.transaction(['s', 'deep']).objectStore('s').getAll();
            all.onsuccess = () => {
                var [blob, file, view, array, date] = all.result;
                log.push([blob instanceof Blob, blob.size, blob.type, blob.id].join());
                log.push([file instanceof File, file.name, file.id].join());
                log.push([view instanceof Uint8Array, Array.from(view).join(''), view.id].join());
                log.push([Array.isArray(array), array.join(''), array.id].join());
                log.push([date instanceof Date, date.getTime(), date.id].join());
                var index = db.transaction('s').objectStore('s').index('byId').get(3);
                index.onsuccess = () => log.push('index' + index.result.id + index.result.length);
                var deep = db.transaction('deep').objectStore('deep').get(1);
                deep.onsuccess = () => log.push('deep' + deep.result.a.size + deep.result.a.b.id);
                var again = db.transaction('s', 'readwrite').objectStore('s').put(blob);
                again.onsuccess = () => log.push('again' + again.result);
            };
        };
    };
";

#[test]
fn a_generated_key_is_written_into_blobs_files_typed_arrays_and_arrays() -> TestResult {
    let mut page = idb_page()?;
    page.eval(GENERATED_KEYS)?;
    settle(&mut page)?;
    assert_eq!(
        page.eval("log.join(';')")?.value,
        "DataError;key1;key2;key3;key4;key5;key6;sourceundefinedundefined;\
         true,5,text/plain,1;true,a.txt,2;true,567,3;true,12,4;true,0,5;index33;deep11;again7"
    );
    Ok(())
}

/// One hundred thousand writes queued in one task, each request listened to.
const BULK_INSERT: &str = r"
    var succeeded = 0, finished = false;
    var open = indexedDB.open('bulk');
    open.onupgradeneeded = () => open.result.createObjectStore('s');
    open.onsuccess = () => {
        var t = open.result.transaction('s', 'readwrite'), store = t.objectStore('s');
        var count = () => { succeeded++; };
        for (var i = 0; i < 100000; i++) store.put({v: i, p: 'payload'}, i).onsuccess = count;
        t.oncomplete = () => { finished = true; };
    };
";

/// A bulk insert must not hold a frame. The clock is unreliable on a shared
/// machine, so this counts what each task after the page's own has to do: the
/// events it dispatches, and what it leaves the collector for later.
#[test]
fn a_bulk_insert_of_100k_records_leaves_every_later_task_small() -> TestResult {
    // A page's heap, not the small one embedders get by default.
    let window = WindowProxy::with_config(ae_gc::GcConfig::default())?;
    let mut page = install(window, &storage())?;
    // The debug build's self-check reads every old object at each collection,
    // which no release build does.
    page.set_remembered_set_verification(false);
    page.eval(BULK_INSERT)?;
    let (mut seen, mut most, mut owed) = (0_u32, 0_u32, 0_usize);
    let mut tasks = 0_u32;
    while let Some(due) = page.next_timer_deadline()? {
        page.run_due_timers(due)?;
        let count: u32 = page.eval("succeeded")?.value.parse()?;
        let delivered = count - seen;
        seen = count;
        // The first task opens the database and runs the page's own loop.
        if delivered > 0 {
            most = most.max(delivered);
            owed = owed.max(page.heap_stats().remembered_owners);
        }
        tasks += 1;
        assert!(tasks < 100_000, "the page never became idle");
    }
    assert_eq!(
        page.eval("[succeeded, finished].join()")?.value,
        "100000,true"
    );
    assert!(most <= 1024, "{most} results dispatched in one task");
    assert!(
        owed <= 2048,
        "{owed} objects left for the next collection to read"
    );
    Ok(())
}

#[test]
fn indexed_db_blocks_opaque_origin_with_security_error() -> TestResult {
    let mut page = WindowProxy::new()?;
    page.install_dom()?;
    let err_name = page
        .eval(
            r#"(() => {
                try {
                    indexedDB.open("x", 1);
                    return "no-error";
                } catch (e) {
                    return e.name;
                }
            })()"#,
        )?
        .value;
    assert_eq!(err_name, "SecurityError");
    Ok(())
}

const THROWING_LISTENERS: &str = r"
    var log = [];
    var open = indexedDB.open('throw', 1);
    open.onupgradeneeded = () => open.result.createObjectStore('s');
    open.onsuccess = () => {
        var db = open.result;
        var t = db.transaction('s', 'readwrite');
        t.onabort = () => log.push('abort:' + (t.error && t.error.name));
        t.oncomplete = () => log.push('complete');
        t.objectStore('s').put(1, 'k').onsuccess = () => { throw new Error('listener'); };
    };
";

#[test]
fn a_throwing_request_listener_aborts_the_transaction() -> TestResult {
    let storage = storage();
    let mut page = page_of(&storage)?;
    page.eval(THROWING_LISTENERS)?;
    settle(&mut page)?;
    assert_eq!(page.eval("log.join()")?.value, "abort:AbortError");
    let mut reader = page_of(&storage)?;
    reader.eval(
        "var out = ''; var r = indexedDB.open('throw'); \
         r.onsuccess = () => { var c = r.result.transaction('s').objectStore('s').count(); \
           c.onsuccess = () => { out = String(c.result); }; };",
    )?;
    settle(&mut reader)?;
    assert_eq!(reader.eval("out")?.value, "0");
    Ok(())
}

const THROWING_UPGRADE: &str = r"
    var log = [];
    var req = indexedDB.open('badupgrade', 1);
    req.onupgradeneeded = () => {
        req.result.createObjectStore('s');
        throw new Error('upgrade');
    };
    req.onerror = () => { log.push('error:' + req.error.name); };
";

#[test]
fn a_throwing_upgrade_listener_aborts_the_upgrade() -> TestResult {
    let mut page = idb_page()?;
    page.eval(THROWING_UPGRADE)?;
    settle(&mut page)?;
    assert_eq!(page.eval("log.join()")?.value, "error:AbortError");
    let out = page.eval(
        r"(() => {
            var made = false, again = indexedDB.open('badupgrade', 1);
            again.onupgradeneeded = () => { made = true; again.result.createObjectStore('s'); };
            again.onsuccess = () => { window.__again = made; };
            return 'started';
        })()",
    )?;
    assert_eq!(out.value, "started");
    settle(&mut page)?;
    assert_eq!(page.eval("window.__again")?.value, "true");
    Ok(())
}

#[test]
fn an_uncaught_top_level_exception_still_commits_the_task() -> TestResult {
    let storage = storage();
    let mut page = page_of(&storage)?;
    page.eval(
        "var log = []; \
         var open = indexedDB.open('events'); \
         open.onupgradeneeded = () => open.result.createObjectStore('s'); \
         open.onsuccess = () => { window.db = open.result; };",
    )?;
    settle(&mut page)?;
    let cut = page.eval(
        "var t = db.transaction('s', 'readwrite'); \
         t.oncomplete = () => log.push('complete'); \
         t.onabort = () => log.push('abort'); \
         t.objectStore('s').put(1, 'k'); \
         throw new Error('top-level');",
    );
    assert!(cut.is_err(), "the script threw");
    settle(&mut page)?;
    assert_eq!(page.eval("log.join()")?.value, "complete");
    let mut reader = page_of(&storage)?;
    reader.eval(
        "var out = ''; var r = indexedDB.open('events'); \
         r.onsuccess = () => { var c = r.result.transaction('s').objectStore('s').count(); \
           c.onsuccess = () => { out = String(c.result); }; };",
    )?;
    settle(&mut reader)?;
    assert_eq!(reader.eval("out")?.value, "1");
    Ok(())
}
