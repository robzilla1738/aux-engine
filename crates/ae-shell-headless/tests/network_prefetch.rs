//! Bounded-parallel subresource prefetch, deadline, and ordering tests.
//!
//! The local server accepts every connection on its own thread and counts how
//! many are in flight at once, so the concurrency assertions observe real
//! sockets rather than timing heuristics.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ae_shell_headless::render::{NetworkPolicy, RenderError, RenderOptions, render_url};

type TestError = Box<dyn std::error::Error>;

const BLUE_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x60, 0x60, 0xf8, 0xff,
    0x1f, 0x00, 0x03, 0x02, 0x01, 0xff, 0xe6, 0x77, 0x0b, 0xae, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

#[test]
fn a_prefetch_after_script_time_gets_a_fresh_network_budget() -> Result<(), TestError> {
    // The page budget bounds fetching, not script execution. A page whose
    // script burns more wall time than the budget must still load images that
    // it connects afterwards: the next prefetch opens a fresh network window.
    let body = "<!doctype html><html><head><style>                html,body{margin:0;width:40px;height:32px}                img{display:block;width:8px;height:8px}                </style></head><body>\
                <script>\
                  var until = Date.now() + 120;\
                  while (Date.now() < until) {}\
                  var image = document.createElement('img');\
                  image.src = '/late.png';\
                  document.body.appendChild(image);\
                </script></body></html>";
    let mut files = HashMap::new();
    files.insert(
        "/page.html".to_owned(),
        reply(200, "text/html", body.as_bytes(), Duration::ZERO),
    );
    files.insert(
        "/late.png".to_owned(),
        reply(200, "image/png", BLUE_PNG, Duration::ZERO),
    );
    let site = Site::start(files)?;
    let mut options = RenderOptions::new(40.0);
    options.network = NetworkPolicy {
        page_deadline: Duration::from_millis(40),
        ..NetworkPolicy::default()
    };
    let page = render_url(&site.url("/page.html"), &options)?;
    let late = site
        .requests()
        .iter()
        .filter(|request| *request == "/late.png")
        .count();
    assert_eq!(late, 1, "the late image is fetched once");
    assert!(
        page.resource_errors.is_empty(),
        "no deadline failure: {:?}",
        page.resource_errors
    );
    assert_eq!(page.diagnostics.resource_timeouts, 0);
    Ok(())
}

#[test]
fn independent_images_are_fetched_concurrently_and_stay_bounded() -> Result<(), TestError> {
    let mut files = HashMap::new();
    let mut body = String::from(
        "<!doctype html><html><head><style>\
         html,body{margin:0;width:40px;height:32px}\
         img{position:absolute;width:8px;height:8px}\
         </style></head><body>",
    );
    for index in 0..12 {
        files.insert(
            format!("/img{index}.png"),
            reply(200, "image/png", BLUE_PNG, Duration::from_millis(150)),
        );
        let _ = write!(
            body,
            "<img src=\"/img{index}.png\" style=\"left:{}px\">",
            index * 2
        );
    }
    body.push_str("</body></html>");
    files.insert(
        "/page.html".to_owned(),
        reply(200, "text/html", body.as_bytes(), Duration::ZERO),
    );
    let site = Site::start(files)?;

    let mut options = RenderOptions::new(40.0);
    options.network = NetworkPolicy {
        prefetch_workers: 6,
        ..NetworkPolicy::default()
    };
    let started = Instant::now();
    let page = render_url(&site.url("/page.html"), &options)?;
    let elapsed = started.elapsed();

    assert_eq!(page.resource_errors.len(), 0, "{:?}", page.resource_errors);
    let requests = site.requests();
    for index in 0..12 {
        let path = format!("/img{index}.png");
        assert_eq!(
            requests.iter().filter(|request| **request == path).count(),
            1,
            "{path} must be fetched exactly once, via prefetch and then the cache"
        );
    }
    let server_max = site.max_in_flight();
    assert!(
        server_max >= 2,
        "prefetch never had two connections in flight (max {server_max})"
    );
    assert!(
        server_max <= 6,
        "prefetch exceeded its six-worker bound (max {server_max})"
    );
    // 12 resources at 150 ms sequential would be 1.8 s. The bound is loose
    // enough for a loaded CI runner while still failing a serial loader.
    assert!(
        elapsed < Duration::from_millis(1_500),
        "twelve delayed images took {elapsed:?}; prefetch did not overlap"
    );
    Ok(())
}

#[test]
fn a_hanging_resource_records_a_deadline_failure_and_the_page_renders() -> Result<(), TestError> {
    let mut files = HashMap::new();
    files.insert(
        "/page.html".to_owned(),
        reply(
            200,
            "text/html",
            b"<!doctype html><html><head><style>\
              html,body{margin:0}#ok{width:8px;height:8px;background:#00ff00}\
              img{width:8px;height:8px}</style></head>\
              <body><div id=ok></div><img src=\"hang.png\" alt=\"\"></body></html>",
            Duration::ZERO,
        ),
    );
    files.insert(
        "/hang.png".to_owned(),
        reply(200, "image/png", BLUE_PNG, Duration::from_millis(800)),
    );
    let site = Site::start(files)?;

    let mut options = RenderOptions::new(40.0);
    options.network = NetworkPolicy {
        document_timeout: Duration::from_secs(5),
        resource_timeout: Duration::from_millis(200),
        page_deadline: Duration::from_secs(3),
        prefetch_workers: 2,
    };
    let started = Instant::now();
    let page = render_url(&site.url("/page.html"), &options)?;
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(2),
        "a hanging resource held the render for {elapsed:?}"
    );
    assert!(
        page.resource_errors.iter().any(|failure| matches!(
            failure.reason,
            ae_shell_headless::render::ResourceFailureReason::Deadline
        )),
        "no deadline failure recorded: {:?}",
        page.resource_errors
    );
    assert!(
        page.diagnostics.resource_timeouts >= 1,
        "diagnostics counted {} timeouts",
        page.diagnostics.resource_timeouts
    );
    let image = ae_codec::decode_png(&page.png)?;
    let pixel = |x: u32, y: u32| {
        let index = ((y * image.width() + x) * 4) as usize;
        let bytes = &image.rgba()[index..index + 4];
        [bytes[0], bytes[1], bytes[2], bytes[3]]
    };
    assert_eq!(pixel(2, 2), [0, 255, 0, 255], "the page still painted");
    Ok(())
}

#[test]
fn sheet_and_script_order_is_unchanged_by_prefetch() -> Result<(), TestError> {
    let mut files = HashMap::new();
    files.insert(
        "/page.html".to_owned(),
        reply(
            200,
            "text/html",
            b"<!doctype html><html><head>\
              <link rel=stylesheet href=\"a.css\"><link rel=stylesheet href=\"b.css\">\
              <style>html,body{margin:0;width:40px;height:32px}\
              #box{position:absolute;left:0;top:0;width:8px;height:8px}\
              #mark{position:absolute;left:8px;top:0;width:8px;height:8px}</style>\
              </head><body><div id=box></div><div id=mark></div>\
              <script src=\"first.js\"></script><script src=\"second.js\"></script>\
              </body></html>",
            Duration::ZERO,
        ),
    );
    // b.css is later in document order but arrives first, so a loader that
    // applied sheets by completion order would keep red.
    files.insert(
        "/a.css".to_owned(),
        reply(
            200,
            "text/css",
            b"#box{background:#ff0000}",
            Duration::from_millis(180),
        ),
    );
    files.insert(
        "/b.css".to_owned(),
        reply(
            200,
            "text/css",
            b"#box{background:#0000ff}",
            Duration::from_millis(20),
        ),
    );
    files.insert(
        "/first.js".to_owned(),
        reply(
            200,
            "text/javascript",
            b"window.__order='a';",
            Duration::from_millis(180),
        ),
    );
    files.insert(
        "/second.js".to_owned(),
        reply(
            200,
            "text/javascript",
            b"document.getElementById('mark').style.backgroundColor=\
              window.__order==='a'?'#00ff00':'#ff0000';",
            Duration::from_millis(20),
        ),
    );
    let site = Site::start(files)?;

    let mut options = RenderOptions::new(40.0);
    options.network = NetworkPolicy {
        prefetch_workers: 4,
        ..NetworkPolicy::default()
    };
    let page = render_url(&site.url("/page.html"), &options)?;
    assert_eq!(page.diagnostics.stylesheets, 3, "two links plus one style");
    assert_eq!(page.diagnostics.scripts_executed, 2);
    assert_eq!(page.diagnostics.script_errors, 0);
    let image = ae_codec::decode_png(&page.png)?;
    let pixel = |x: u32, y: u32| {
        let index = ((y * image.width() + x) * 4) as usize;
        let bytes = &image.rgba()[index..index + 4];
        [bytes[0], bytes[1], bytes[2], bytes[3]]
    };
    assert_eq!(pixel(2, 2), [0, 0, 255, 255], "later sheet must win");
    assert_eq!(
        pixel(10, 2),
        [0, 255, 0, 255],
        "the first script must run before the second"
    );
    Ok(())
}

/// Loads a page with `body` using six workers. Its modules record themselves in
/// `order`, and `done` turns the mark green when `order` is what the test wants.
fn load_modules(
    body: &str,
    scripts: impl IntoIterator<Item = (&'static str, Reply)>,
) -> Result<(Site, ae_shell_headless::render::RenderedPage), TestError> {
    let mut files: HashMap<String, Reply> = scripts
        .into_iter()
        .map(|(path, reply)| (path.to_owned(), reply))
        .collect();
    let html = format!(
        "<!doctype html><html><head><style>html,body{{margin:0}}\
         #mark{{width:8px;height:8px;background:#ff0000}}</style>\
         <script>window.order=[];window.done=function(want){{\
         document.getElementById('mark').style.background=\
         order.join()===want?'#00ff00':'#ff0000';}}</script>\
         </head><body><div id=mark></div>{body}</body></html>"
    );
    files.insert(
        "/page.html".to_owned(),
        reply(200, "text/html", html.as_bytes(), Duration::ZERO),
    );
    let site = Site::start(files)?;
    let mut options = RenderOptions::new(40.0);
    options.network = NetworkPolicy {
        prefetch_workers: 6,
        ..NetworkPolicy::default()
    };
    let page = render_url(&site.url("/page.html"), &options)?;
    Ok((site, page))
}

/// Asserts that the page's modules ran in the order the test wanted and that each
/// of `paths` was requested once and nothing else was.
fn assert_modules_ran(
    site: &Site,
    page: &ae_shell_headless::render::RenderedPage,
    paths: &[&str],
) -> Result<(), TestError> {
    let mut requests = site.requests();
    requests.retain(|path| path != "/page.html");
    requests.sort();
    let mut wanted: Vec<&str> = paths.to_vec();
    wanted.sort_unstable();
    assert_eq!(requests, wanted, "each module is requested once");
    assert_eq!(page.script_error_messages, Vec::<String>::new());
    let image = ae_codec::decode_png(&page.png)?;
    assert_eq!(
        image.rgba()[..4],
        [0, 255, 0, 255],
        "modules ran out of order"
    );
    Ok(())
}

#[test]
fn a_module_graph_is_fetched_a_level_at_a_time() -> Result<(), TestError> {
    // Every reply below waits for the requests of its whole level, so a loader
    // that asks for one module at a time leaves replies impatient.
    let (site, page) = load_modules(
        "<script type=module src='/main.js'></script>",
        [
            (
                "/main.js",
                script(
                    "import './a.js'; import './b.js'; import './c.js';\
                     order.push('main'); done('leaf,a,b,c,main');",
                    0,
                ),
            ),
            (
                "/a.js",
                script("import './deep/leaf.js'; order.push('a');", 5),
            ),
            ("/b.js", script("import './a.js'; order.push('b');", 5)),
            (
                "/c.js",
                // A cycle back to the entry must neither hang nor refetch it.
                script("import './main.js'; order.push('c');", 5),
            ),
            ("/deep/leaf.js", script("order.push('leaf');", 0)),
        ],
    )?;
    assert_eq!(site.impatient(), Vec::<String>::new());
    assert_modules_ran(
        &site,
        &page,
        &["/main.js", "/a.js", "/b.js", "/c.js", "/deep/leaf.js"],
    )
}

#[test]
fn imports_of_inline_and_preloaded_modules_are_fetched_together() -> Result<(), TestError> {
    let (site, page) = load_modules(
        "<link rel=modulepreload href='/hinted.js'>\
         <script type=module>import './a.js'; import './b.js';\
         order.push('inline'); done('a,b,inline');</script>\
         <script type=module>import './hinted.js';\
         done('a,b,inline,hinted');</script>",
        [
            ("/a.js", script("order.push('a');", 4)),
            ("/b.js", script("order.push('b');", 4)),
            ("/hinted.js", script("order.push('hinted');", 4)),
        ],
    )?;
    assert_eq!(site.impatient(), Vec::<String>::new());
    assert_modules_ran(&site, &page, &["/a.js", "/b.js", "/hinted.js"])
}

#[test]
fn a_dynamic_import_fetches_its_dependencies_together() -> Result<(), TestError> {
    let (site, page) = load_modules(
        "<script type=module>const name = 'lazy';\
         import(`./${name}.js`).then(() => done('x,y,lazy'));</script>",
        [
            (
                "/lazy.js",
                script("import './x.js'; import './y.js'; order.push('lazy');", 0),
            ),
            ("/x.js", script("order.push('x');", 4)),
            ("/y.js", script("order.push('y');", 4)),
        ],
    )?;
    assert_eq!(site.impatient(), Vec::<String>::new());
    assert_modules_ran(&site, &page, &["/lazy.js", "/x.js", "/y.js"])
}

#[test]
fn mapped_and_quoted_imports_are_not_guessed() -> Result<(), TestError> {
    // `lib` names no URL without the import map, and an import inside a string
    // or a comment is not one.
    let (site, page) = load_modules(
        "<script type=importmap>{\"imports\":{\"lib\":\"/vendor/lib.js\"}}</script>\
         <script type=module src='/main.js'></script>",
        [
            (
                "/main.js",
                script(
                    "import 'lib'; // import './commented.js'\n\
                     order.push(\"import './quoted.js'\".length); done('lib,20');",
                    0,
                ),
            ),
            (
                "/vendor/lib.js",
                script("import './part.js'; order.push('lib');", 0),
            ),
            ("/vendor/part.js", script("", 0)),
        ],
    )?;
    assert_modules_ran(
        &site,
        &page,
        &["/main.js", "/vendor/lib.js", "/vendor/part.js"],
    )
}

#[test]
fn a_chain_deeper_than_one_wave_still_loads() -> Result<(), TestError> {
    let paths: Vec<&'static str> = vec![
        "/n0.js", "/n1.js", "/n2.js", "/n3.js", "/n4.js", "/n5.js", "/n6.js", "/n7.js", "/n8.js",
        "/n9.js", "/n10.js", "/n11.js", "/n12.js", "/n13.js", "/n14.js", "/n15.js", "/n16.js",
        "/n17.js", "/n18.js", "/n19.js",
    ];
    let scripts = paths.iter().enumerate().map(|(index, path)| {
        let source = match paths.get(index + 1) {
            Some(next) if index == 0 => {
                format!("import '{next}'; order.push('first'); done('last,first');")
            }
            Some(next) => format!("import '{next}';"),
            None => "order.push('last');".to_owned(),
        };
        (*path, script(&source, 0))
    });
    let (site, page) = load_modules("<script type=module src='/n0.js'></script>", scripts)?;
    assert_modules_ran(&site, &page, &paths)
}

#[test]
fn a_module_that_cannot_load_fails_where_it_is_imported() -> Result<(), TestError> {
    let (site, page) = load_modules(
        "<script type=module src='/main.js'></script>\
         <script type=module>done('');</script>",
        [
            (
                "/main.js",
                script(
                    "import './missing.js'; import './page.js'; order.push('main');",
                    0,
                ),
            ),
            (
                "/page.js",
                reply(200, "text/html", b"import './never.js';", Duration::ZERO),
            ),
        ],
    )?;
    let requests = site.requests();
    assert!(
        !requests.iter().any(|path| path == "/never.js"),
        "a response that is not a script has no imports: {requests:?}"
    );
    for path in ["/missing.js", "/page.js"] {
        assert_eq!(requests.iter().filter(|seen| *seen == path).count(), 1);
    }
    // The engine reads the last import first and stops there. The other failure is
    // one the page never saw, so it is not reported.
    assert_eq!(page.resource_errors.len(), 1, "{:?}", page.resource_errors);
    assert!(
        page.resource_errors
            .iter()
            .all(|failure| failure.reference.ends_with("/page.js")),
        "{:?}",
        page.resource_errors
    );
    assert_eq!(
        page.script_error_messages.len(),
        1,
        "{:?}",
        page.script_error_messages
    );
    let image = ae_codec::decode_png(&page.png)?;
    assert_eq!(image.rgba()[..4], [0, 255, 0, 255], "`/main.js` ran");
    Ok(())
}

#[test]
fn a_document_over_budget_is_a_typed_timeout() -> Result<(), TestError> {
    let mut files = HashMap::new();
    files.insert(
        "/slow.html".to_owned(),
        reply(
            200,
            "text/html",
            b"<!doctype html><html><body></body></html>",
            Duration::from_millis(800),
        ),
    );
    let site = Site::start(files)?;
    let mut options = RenderOptions::new(40.0);
    options.network = NetworkPolicy {
        document_timeout: Duration::from_millis(150),
        ..NetworkPolicy::default()
    };
    let error = render_url(&site.url("/slow.html"), &options)
        .err()
        .ok_or("a stalled document fetch must fail")?;
    assert!(
        matches!(
            error,
            RenderError::Network(ae_shell_headless::render::NetworkError::Timeout { .. })
        ),
        "{error}"
    );
    Ok(())
}

struct Reply {
    status: u16,
    content_type: String,
    body: Vec<u8>,
    delay: Duration,
    /// Requests the server must have seen before it sends this reply.
    after_requests: usize,
}

fn reply(status: u16, content_type: &str, body: &[u8], delay: Duration) -> Reply {
    Reply {
        status,
        content_type: content_type.to_owned(),
        body: body.to_vec(),
        delay,
        after_requests: 0,
    }
}

/// A script the server holds back until it has seen `after_requests` requests.
fn script(source: &str, after_requests: usize) -> Reply {
    Reply {
        after_requests,
        ..reply(200, "text/javascript", source.as_bytes(), Duration::ZERO)
    }
}

struct State {
    files: Mutex<HashMap<String, Reply>>,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    requests: Mutex<Vec<String>>,
    /// Replies sent although the requests they were held for never came.
    impatient: Mutex<Vec<String>>,
    handlers: Mutex<Vec<JoinHandle<()>>>,
}

struct Site {
    address: SocketAddr,
    shutdown: Arc<AtomicBool>,
    state: Arc<State>,
    accept: Option<JoinHandle<()>>,
}

impl Site {
    fn start(files: HashMap<String, Reply>) -> Result<Self, TestError> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let state = Arc::new(State {
            files: Mutex::new(files),
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
            impatient: Mutex::new(Vec::new()),
            handlers: Mutex::new(Vec::new()),
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let accept_state = Arc::clone(&state);
        let accept_shutdown = Arc::clone(&shutdown);
        let accept = thread::spawn(move || {
            accept_loop(listener, &accept_state, &accept_shutdown);
        });
        Ok(Self {
            address,
            shutdown,
            state,
            accept: Some(accept),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    fn max_in_flight(&self) -> usize {
        self.state.max_in_flight.load(Ordering::SeqCst)
    }

    fn impatient(&self) -> Vec<String> {
        self.state
            .impatient
            .lock()
            .map(|paths| paths.clone())
            .unwrap_or_default()
    }

    fn requests(&self) -> Vec<String> {
        self.state
            .requests
            .lock()
            .map(|requests| requests.clone())
            .unwrap_or_default()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        if let Ok(mut handlers) = self.state.handlers.lock() {
            for handler in handlers.drain(..) {
                let _ = handler.join();
            }
        }
    }
}

fn accept_loop(listener: TcpListener, state: &Arc<State>, shutdown: &AtomicBool) {
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((socket, _)) => {
                let handler_state = Arc::clone(state);
                let handle = thread::spawn(move || serve(socket, &handler_state));
                if let Ok(mut handlers) = state.handlers.lock() {
                    handlers.push(handle);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(_) => break,
        }
    }
    drop(listener);
}

fn serve(mut socket: TcpStream, state: &State) {
    let _ = socket.set_nonblocking(false);
    let _ = socket.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = socket.set_write_timeout(Some(Duration::from_secs(2)));
    let target = read_target(&mut socket);
    if let Ok(mut requests) = state.requests.lock() {
        requests.push(target.clone());
    }
    let (status, content_type, body, delay, after_requests) = state
        .files
        .lock()
        .ok()
        .and_then(|files| {
            files.get(&target).map(|reply| {
                (
                    reply.status,
                    reply.content_type.clone(),
                    reply.body.clone(),
                    reply.delay,
                    reply.after_requests,
                )
            })
        })
        .unwrap_or((
            404,
            "text/plain".to_owned(),
            b"missing".to_vec(),
            Duration::ZERO,
            0,
        ));
    let in_flight = state.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    state.max_in_flight.fetch_max(in_flight, Ordering::SeqCst);
    if !delay.is_zero() {
        thread::sleep(delay);
    }
    let held_since = Instant::now();
    while state.requests.lock().map_or(0, |seen| seen.len()) < after_requests {
        if held_since.elapsed() > Duration::from_secs(2) {
            if let Ok(mut impatient) = state.impatient.lock() {
                impatient.push(target);
            }
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    let _ = write_reply(&mut socket, status, &content_type, &body);
    state.in_flight.fetch_sub(1, Ordering::SeqCst);
}

fn read_target(socket: &mut TcpStream) -> String {
    let mut buffer = Vec::new();
    let mut byte = [0u8; 1];
    while buffer.len() < 65_536 {
        if socket.read(&mut byte).ok() != Some(1) {
            break;
        }
        buffer.push(byte[0]);
        if buffer.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buffer);
    text.split_whitespace().nth(1).unwrap_or("/").to_owned()
}

fn write_reply(
    socket: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    socket.write_all(head.as_bytes())?;
    socket.write_all(body)?;
    socket.flush()
}
