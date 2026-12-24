//! A renderer that says whatever it likes, speaking the loader protocol to an
//! endpoint, against real loopback servers. Whatever it claims, it gets what a
//! page of the endpoint's document would get.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ae_base::StoragePartitionId;
use ae_ipc::KernelChannel;
use ae_ipc_schema::generated::loader as wire;
use ae_ipc_schema::generated::types::LoadId;
use ae_net::address::AddressSpace;
use ae_net::partition::NetworkPartitionKey;
use ae_net::service::NetworkService;
use ae_net::ua::{Platform, UserAgent};
use ae_url::Url;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// One request a server received.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    received: usize,
}

/// What a route answers.
#[derive(Clone)]
struct Answer {
    status: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
    then: Then,
}

/// What follows the body.
#[derive(Clone)]
enum Then {
    /// Nothing: the response is complete.
    Done,
    /// Nothing for a long while, with the response unfinished.
    Stall,
    /// Nothing until the client goes, which is counted.
    Watched(Arc<AtomicUsize>),
    /// The body again and again until the client goes, counting what it took.
    Endless(Arc<AtomicUsize>),
}

fn answer(content_type: &str, body: impl Into<Vec<u8>>) -> Answer {
    Answer {
        status: "200 OK",
        headers: vec![("Content-Type", content_type.to_owned())],
        body: body.into(),
        then: Then::Done,
    }
}

impl Answer {
    fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    fn then(mut self, then: Then) -> Self {
        self.then = then;
        self
    }

    fn status(mut self, status: &'static str) -> Self {
        self.status = status;
        self
    }
}

type Route = dyn Fn(&Seen) -> Answer + Send + Sync;

struct Server {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    fn start(route: impl Fn(&Seen) -> Answer + Send + Sync + 'static) -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let route: Arc<Route> = Arc::new(route);
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (route, log) = (Arc::clone(&route), Arc::clone(&log));
                std::thread::spawn(move || {
                    let _ = serve(stream, route.as_ref(), &log);
                });
            }
        });
        Ok(Self { port, seen })
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// The same server under the name that is another site.
    fn other_site(&self, path: &str) -> String {
        format!("http://localhost:{}{path}", self.port)
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

fn serve(stream: TcpStream, route: &Route, log: &Mutex<Vec<Seen>>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut words = line.split_whitespace();
    let method = words.next().unwrap_or_default().to_owned();
    let path = words.next().unwrap_or_default().to_owned();
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let Some((name, value)) = line.trim_end().split_once(':') else {
            break;
        };
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let length = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let received = reader.take(length).read_to_end(&mut Vec::new())?;
    let seen = Seen {
        method,
        path,
        headers,
        received,
    };
    let reply = route(&seen);
    log.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(seen);
    let mut head = format!(
        "HTTP/1.1 {}\r\nConnection: close\r\nCache-Control: no-store\r\n",
        reply.status,
    );
    if matches!(reply.then, Then::Done) {
        head = head + "Content-Length: " + &reply.body.len().to_string() + "\r\n";
    }
    for (name, value) in &reply.headers {
        head = head + name + ": " + value + "\r\n";
    }
    head.push_str("\r\n");
    let mut stream = stream;
    stream.write_all(head.as_bytes())?;
    stream.write_all(&reply.body)?;
    match reply.then {
        Then::Done => Ok(()),
        Then::Stall => {
            std::thread::sleep(Duration::from_secs(30));
            Ok(())
        }
        Then::Watched(gone) => {
            stream.set_read_timeout(Some(Duration::from_secs(60)))?;
            if stream.read(&mut [0; 64])? == 0 {
                gone.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        }
        Then::Endless(taken) => loop {
            stream.write_all(&reply.body)?;
            taken.fetch_add(reply.body.len(), Ordering::Relaxed);
        },
    }
}

/// What came back for one load.
#[derive(Debug, Default)]
struct Got {
    redirects: Vec<String>,
    head: Option<wire::ResponseHead>,
    body: Vec<u8>,
    failure: Option<wire::LoadErrorCode>,
}

impl Got {
    fn header(&self, name: &str) -> Option<&str> {
        let headers = &self.head.as_ref()?.headers;
        let header = headers.iter().find(|header| header.name == name)?;
        Some(&header.value)
    }

    /// Fails unless the load ended with `code` and gave nothing away.
    fn refused(&self, code: wire::LoadErrorCode) -> TestResult {
        if self.failure == Some(code) && self.head.is_none() && self.body.is_empty() {
            return Ok(());
        }
        Err(format!("expected {code:?}, got {self:?}").into())
    }

    fn delivered(&self, body: &[u8]) -> TestResult {
        if self.failure.is_none() && self.head.is_some() && self.body == body {
            return Ok(());
        }
        Err(format!("expected the response, got {self:?}").into())
    }
}

/// The renderer's end of an endpoint for a document at `document`.
struct Hostile {
    /// Framing is the same at both ends, and this end has a receive deadline.
    channel: KernelChannel,
    /// Dropping it is the browser taking the endpoint back.
    revoker: super::Revoker,
    next: u64,
}

/// A request as the renderer claims it.
struct Claim {
    url: String,
    method: wire::HttpMethod,
    headers: Vec<(&'static str, &'static str)>,
    mode: wire::RequestMode,
    credentials: wire::CredentialsMode,
    destination: wire::RequestDestination,
}

fn claim(url: impl Into<String>, mode: wire::RequestMode) -> Claim {
    Claim {
        url: url.into(),
        method: wire::HttpMethod::Get,
        headers: Vec::new(),
        mode,
        credentials: wire::CredentialsMode::Include,
        destination: wire::RequestDestination::Empty,
    }
}

fn network() -> TestResult<Arc<NetworkService>> {
    let agent = UserAgent::chromium_compatible(Platform::Linux, 140);
    Ok(Arc::new(NetworkService::with_platform_tls(agent)?))
}

impl Hostile {
    fn open(
        network: &Arc<NetworkService>,
        document: &str,
        space: AddressSpace,
    ) -> TestResult<Self> {
        Self::open_in(network, document, space, &Arc::default())
    }

    /// An endpoint of the renderer process that `renderer` counts.
    fn open_in(
        network: &Arc<NetworkService>,
        document: &str,
        space: AddressSpace,
        renderer: &Arc<super::RendererBudget>,
    ) -> TestResult<Self> {
        let url = Url::parse(document)?;
        let key = NetworkPartitionKey::from_urls(StoragePartitionId::new(1), &url, &url)
            .ok_or("no partition for the document")?;
        let (endpoint, revoker) = super::open(Arc::clone(network), key, (space, None), renderer)?;
        let stream = UnixStream::from(endpoint);
        Ok(Self {
            channel: KernelChannel::from_stream(stream),
            revoker,
            next: 1,
        })
    }

    /// The `Start` for `claim` under `load_id`.
    fn start(claim: &Claim, load_id: LoadId, body: bool) -> wire::ClientToNetwork {
        let request = wire::RequestDescriptor {
            url: claim.url.clone(),
            method: claim.method.clone(),
            headers: claim
                .headers
                .iter()
                .map(|(name, value)| wire::Header {
                    name: (*name).to_owned(),
                    value: (*value).to_owned(),
                })
                .collect(),
            destination: claim.destination,
            mode: claim.mode,
            credentials: claim.credentials,
            redirect: wire::RedirectMode::Follow,
            referrer: String::new(),
            referrer_policy: wire::ReferrerPolicy::Default,
            integrity: String::new(),
            cache: wire::CacheMode::Default,
            priority: wire::RequestPriority::Medium,
            keepalive: false,
            policy_container: None,
        };
        wire::ClientToNetwork::Start {
            load_id,
            request,
            request_body: body.then(|| wire::BodyPipeHandle::new(1)).flatten(),
            initial_credit: 1 << 20,
        }
    }

    fn send(&mut self, message: wire::ClientToNetwork) -> TestResult {
        let encoded =
            wire::encode_client_to_network(message).map_err(|err| format!("encode: {err:?}"))?;
        self.channel.send_raw(&encoded.bytes)?;
        Ok(())
    }

    fn receive(&mut self) -> TestResult<wire::NetworkToClient> {
        let payload = self.channel.recv_raw_within(Duration::from_secs(10))?;
        Ok(wire::decode_network_to_client(&payload, &[])
            .map_err(|err| format!("decode: {err:?}"))?)
    }

    fn next_id(&mut self) -> TestResult<LoadId> {
        let load_id = LoadId::new(self.next).ok_or("no load id")?;
        self.next += 1;
        Ok(load_id)
    }

    fn load(&mut self, claim: &Claim) -> TestResult<Got> {
        let load_id = self.next_id()?;
        self.send(Self::start(claim, load_id, false))?;
        let mut got = Got::default();
        loop {
            match self.receive()? {
                wire::NetworkToClient::Redirect { location, .. } => got.redirects.push(location),
                wire::NetworkToClient::Head { head, .. } => got.head = Some(head),
                wire::NetworkToClient::Data { bytes, .. } => got.body.extend_from_slice(&bytes),
                wire::NetworkToClient::End { .. } => return Ok(got),
                wire::NetworkToClient::Failed { code, .. } => {
                    got.failure = Some(code);
                    return Ok(got);
                }
            }
        }
    }
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x02\0\0\0";

/// A document's own server and another origin's, both on this machine.
fn two_origins(
    other: impl Fn(&Seen) -> Answer + Send + Sync + 'static,
) -> TestResult<(Server, Server, Hostile)> {
    let own = Server::start(|_| answer("text/plain", "own"))?;
    let other = Server::start(other)?;
    let renderer = Hostile::open(&network()?, &own.url("/"), AddressSpace::Loopback)?;
    Ok((own, other, renderer))
}

#[test]
fn a_cors_response_is_handed_over_only_when_it_grants_this_origin() -> TestResult {
    let origin = Arc::new(Mutex::new(String::new()));
    let granted = Arc::clone(&origin);
    let (own, other, mut renderer) = two_origins(move |seen| {
        let reply = answer("application/json", "{\"secret\":1}")
            .header("Set-Cookie", "a=b")
            .header("X-Hidden", "1")
            .header("X-Shown", "1")
            .header("Access-Control-Expose-Headers", "X-Shown, Set-Cookie");
        let granted = granted.lock().unwrap_or_else(PoisonError::into_inner);
        match seen.path.as_str() {
            "/star" => reply.header("Access-Control-Allow-Origin", "*"),
            "/named" => reply.header("Access-Control-Allow-Origin", granted.clone()),
            "/credentialed" => reply
                .header("Access-Control-Allow-Origin", granted.clone())
                .header("Access-Control-Allow-Credentials", "true"),
            "/stranger" => reply.header("Access-Control-Allow-Origin", "https://other.example"),
            _ => reply,
        }
    })?;
    *origin.lock().unwrap_or_else(PoisonError::into_inner) =
        format!("http://127.0.0.1:{}", own.port);
    let cors = |path: &str| claim(other.url(path), wire::RequestMode::Cors);

    for path in ["/none", "/stranger", "/star", "/named"] {
        renderer
            .load(&cors(path))?
            .refused(wire::LoadErrorCode::BlockedByCors)?;
    }
    let got = renderer.load(&cors("/credentialed"))?;
    got.delivered(b"{\"secret\":1}")?;
    assert_eq!(got.header("x-shown"), Some("1"));
    assert_eq!(got.header("x-hidden"), None);
    assert_eq!(got.header("set-cookie"), None);
    let mut anonymous = cors("/star");
    anonymous.credentials = wire::CredentialsMode::Omit;
    renderer.load(&anonymous)?.delivered(b"{\"secret\":1}")?;
    Ok(())
}

#[test]
fn a_request_that_needs_leave_is_not_sent_without_it() -> TestResult {
    let (own, other, mut renderer) = two_origins(|seen| {
        let reply = answer("text/plain", "done").header("Access-Control-Allow-Origin", "*");
        if seen.path == "/open" {
            reply
                .header("Access-Control-Allow-Methods", "DELETE")
                .header("Access-Control-Allow-Headers", "x-custom")
        } else {
            reply
        }
    })?;
    let mut delete = claim(other.url("/closed"), wire::RequestMode::Cors);
    delete.method = wire::HttpMethod::Delete;
    delete.headers = vec![("x-custom", "1")];
    delete.credentials = wire::CredentialsMode::Omit;
    renderer
        .load(&delete)?
        .refused(wire::LoadErrorCode::BlockedByCors)?;
    delete.url = other.url("/open");
    renderer.load(&delete)?.delivered(b"done")?;
    let seen = other.seen();
    let methods: Vec<(&str, &str)> = seen
        .iter()
        .map(|seen| (seen.method.as_str(), seen.path.as_str()))
        .collect();
    assert_eq!(
        methods,
        [
            ("OPTIONS", "/closed"),
            ("OPTIONS", "/open"),
            ("DELETE", "/open")
        ]
    );
    let origin = format!("http://127.0.0.1:{}", own.port);
    assert_eq!(seen[0].headers.get("origin"), Some(&origin));
    assert_eq!(
        seen[0].headers.get("access-control-request-method"),
        Some(&"DELETE".to_owned())
    );
    assert_eq!(
        seen[0].headers.get("access-control-request-headers"),
        Some(&"x-custom".to_owned())
    );
    Ok(())
}

#[test]
fn no_cors_hands_over_only_what_an_element_can_use() -> TestResult {
    let (_own, other, mut renderer) = two_origins(|seen| match seen.path.as_str() {
        "/json" => answer("application/json", "{\"secret\":1}"),
        "/untyped-json" => answer("text/plain", "{\"secret\":1}"),
        "/text" => answer("text/plain", "The password is swordfish.")
            .header("X-Content-Type-Options", "nosniff"),
        // Nothing in its bytes tells prose from a script, and nothing parses
        // it to find out: Chrome hands this over too.
        "/prose" => answer("text/plain", "The password is swordfish."),
        "/page" => answer("text/html", "<!doctype html><p>secret"),
        "/fake-image" => answer("image/png", "secret"),
        "/image" => answer("application/octet-stream", PNG).header("X-Secret", "1"),
        "/script" => answer("text/javascript", "var a = 1"),
        "/sheet" => answer("text/css", "p{}"),
        "/plain-script" => answer("text/plain", "var a = 1;"),
        _ => answer("text/plain", "").status("404 Not Found"),
    })?;
    let no_cors = |path: &str| claim(other.url(path), wire::RequestMode::NoCors);
    for path in ["/json", "/untyped-json", "/text", "/page", "/fake-image"] {
        renderer
            .load(&no_cors(path))?
            .refused(wire::LoadErrorCode::BlockedByOrb)?;
    }
    for (path, body) in [
        ("/image", PNG),
        ("/script", b"var a = 1"),
        ("/sheet", b"p{}"),
        ("/plain-script", b"var a = 1;"),
        ("/prose", b"The password is swordfish."),
    ] {
        let got = renderer.load(&no_cors(path))?;
        got.delivered(body)?;
        let head = got.head.as_ref().ok_or("no head")?;
        assert_eq!(head.response_type, wire::ResponseType::Opaque, "{path}");
        assert_eq!(got.header("x-secret"), None, "{path}");
    }
    Ok(())
}

#[test]
fn a_blocked_response_is_empty_to_a_script_and_an_error_to_an_element() -> TestResult {
    let (_own, other, mut renderer) = two_origins(|seen| match seen.path.as_str() {
        "/gone" => answer("application/json", "{\"secret\":1}").status("404 Not Found"),
        "/strict" => answer("text/html", "<p>secret").header("X-Content-Type-Options", "nosniff"),
        _ => answer("application/json", "{\"secret\":1}").header("X-Secret", "1"),
    })?;
    for path in ["/json", "/gone", "/strict"] {
        let mut beacon = claim(other.url(path), wire::RequestMode::NoCors);
        renderer
            .load(&beacon)?
            .refused(wire::LoadErrorCode::BlockedByOrb)?;
        beacon.destination = wire::RequestDestination::Fetch;
        let got = renderer.load(&beacon)?;
        got.delivered(b"")?;
        let head = got.head.ok_or("no head")?;
        assert_eq!(head.response_type, wire::ResponseType::Opaque, "{path}");
        assert_eq!(head.status, 200, "{path}");
        assert!(head.headers.is_empty(), "{path}: {:?}", head.headers);
        assert_eq!(head.content_length, None, "{path}");
    }
    Ok(())
}

#[test]
fn no_cors_to_another_origin_takes_no_method_or_header_of_the_pages_choosing() -> TestResult {
    let (own, other, mut renderer) = two_origins(|_| answer("text/css", "p{}"))?;
    let mut put = claim(other.url("/a"), wire::RequestMode::NoCors);
    put.method = wire::HttpMethod::Put;
    let mut custom = claim(other.url("/b"), wire::RequestMode::NoCors);
    custom.headers = vec![("x-custom", "1")];
    let mut json = claim(other.url("/c"), wire::RequestMode::NoCors);
    json.method = wire::HttpMethod::Post;
    json.headers = vec![("content-type", "application/json")];
    for claim in [&put, &custom, &json] {
        renderer
            .load(claim)?
            .refused(wire::LoadErrorCode::BlockedByCors)?;
    }
    assert!(other.seen().is_empty(), "{:?}", other.seen());
    // Within the document's own origin they are its business.
    custom.url = own.url("/b");
    renderer.load(&custom)?.delivered(b"own")?;
    Ok(())
}

#[test]
fn same_origin_and_navigation_requests_stay_in_the_origin() -> TestResult {
    let other = Server::start(|_| answer("text/html", "<p>secret"))?;
    let target = other.url("/secret");
    let own = Server::start(move |seen| match seen.path.as_str() {
        "/away" => answer("text/plain", "")
            .status("302 Found")
            .header("Location", target.clone()),
        _ => answer("text/html", "own"),
    })?;
    let mut renderer = Hostile::open(&network()?, &own.url("/"), AddressSpace::Loopback)?;
    for mode in [wire::RequestMode::SameOrigin, wire::RequestMode::Navigate] {
        renderer
            .load(&claim(own.url("/"), mode))?
            .delivered(b"own")?;
        for url in [other.url("/secret"), own.url("/away")] {
            let got = renderer.load(&claim(url, mode))?;
            assert!(got.redirects.is_empty(), "{got:?}");
            assert!(got.head.is_none() && got.body.is_empty(), "{got:?}");
            assert!(got.failure.is_some(), "{got:?}");
        }
    }
    assert!(other.seen().is_empty(), "{:?}", other.seen());
    Ok(())
}

#[test]
fn headers_that_belong_to_the_browser_are_refused() -> TestResult {
    let (own, _other, mut renderer) = two_origins(|_| answer("text/plain", ""))?;
    for header in [
        ("cookie", "session=1"),
        ("Cookie", "session=1"),
        ("origin", "https://bank.example"),
        ("referer", "https://bank.example/"),
        ("host", "bank.example"),
        ("sec-fetch-site", "same-origin"),
        ("proxy-authorization", "Basic eA=="),
        ("access-control-request-method", "PUT"),
        ("x-method-override", "TRACE"),
        ("x-split", "a\r\nCookie: session=1"),
    ] {
        let mut forged = claim(own.url("/"), wire::RequestMode::SameOrigin);
        forged.headers = vec![header];
        renderer
            .load(&forged)?
            .refused(wire::LoadErrorCode::BlockedByPolicy)?;
    }
    assert!(own.seen().is_empty(), "{:?}", own.seen());
    Ok(())
}

#[test]
fn cookies_follow_the_credentials_mode_and_the_site() -> TestResult {
    let network = network()?;
    let back = Arc::new(Mutex::new(String::new()));
    let returning = Arc::clone(&back);
    let server = Server::start(move |seen| match seen.path.as_str() {
        "/login" => answer("text/plain", "")
            .header("Set-Cookie", "strict=1; SameSite=Strict; Path=/")
            .header("Set-Cookie", "lax=1; SameSite=Lax; Path=/"),
        // Back to this site after a stop on another.
        "/bounce" => answer("text/plain", "").status("302 Found").header(
            "Location",
            returning
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        ),
        _ => answer("text/css", "p{}"),
    })?;
    // Back to the original site after a stop on another one: the chain crossed
    // sites, so the return request is still cross-site and carries no cookies.
    *back.lock().unwrap_or_else(PoisonError::into_inner) = server.url("/return");
    let other_port = Server::start(|_| answer("text/plain", ""))?;
    let cookies = |server: &Server, path: &str| {
        server
            .seen()
            .into_iter()
            .rev()
            .find(|seen| seen.path == path)
            .map(|seen| {
                let mut cookies: Vec<String> = seen
                    .headers
                    .get("cookie")
                    .map(|header| header.split("; ").map(str::to_owned).collect())
                    .unwrap_or_default();
                cookies.sort();
                cookies
            })
    };

    let mut own = Hostile::open(&network, &server.url("/"), AddressSpace::Loopback)?;
    own.load(&claim(server.url("/login"), wire::RequestMode::SameOrigin))?;
    let both = Some(vec!["lax=1".to_owned(), "strict=1".to_owned()]);
    let none = Some(Vec::new());
    own.load(&claim(server.url("/mine"), wire::RequestMode::NoCors))?;
    assert_eq!(cookies(&server, "/mine"), both);
    let mut omitted = claim(server.url("/omitted"), wire::RequestMode::NoCors);
    omitted.credentials = wire::CredentialsMode::Omit;
    own.load(&omitted)?;
    assert_eq!(cookies(&server, "/omitted"), none);

    // A document of another origin on the same site.
    let mut sibling = Hostile::open(&network, &other_port.url("/"), AddressSpace::Loopback)?;
    let mut same_origin_only = claim(server.url("/sibling-default"), wire::RequestMode::NoCors);
    same_origin_only.credentials = wire::CredentialsMode::SameOrigin;
    sibling.load(&same_origin_only)?;
    assert_eq!(cookies(&server, "/sibling-default"), none);
    sibling.load(&claim(server.url("/sibling"), wire::RequestMode::NoCors))?;
    assert_eq!(cookies(&server, "/sibling"), both);

    // A document of another site.
    let mut stranger = Hostile::open(&network, "http://stranger.example/", AddressSpace::Loopback)?;
    stranger.load(&claim(server.url("/stranger"), wire::RequestMode::NoCors))?;
    assert_eq!(cookies(&server, "/stranger"), none);

    // A request that crossed sites on the way stays cross-site.
    own.load(&claim(
        server.other_site("/bounce"),
        wire::RequestMode::NoCors,
    ))?;
    assert_eq!(cookies(&server, "/return"), none);
    Ok(())
}

#[test]
fn a_public_document_needs_leave_to_reach_this_machine() -> TestResult {
    let server = Server::start(|seen| {
        let reply = answer("text/css", "p{}")
            .header("Access-Control-Allow-Origin", "https://public.example")
            .header("Access-Control-Allow-Credentials", "true");
        if seen.path == "/willing" {
            reply.header("Access-Control-Allow-Private-Network", "true")
        } else {
            reply
        }
    })?;
    let network = network()?;
    let mut insecure = Hostile::open(&network, "http://public.example/", AddressSpace::Public)?;
    let mut secure = Hostile::open(&network, "https://public.example/", AddressSpace::Public)?;
    for mode in [wire::RequestMode::NoCors, wire::RequestMode::Cors] {
        insecure
            .load(&claim(server.url("/willing"), mode))?
            .refused(wire::LoadErrorCode::BlockedByPolicy)?;
    }
    assert!(server.seen().is_empty(), "{:?}", server.seen());

    let unwilling = secure.load(&claim(server.url("/unwilling"), wire::RequestMode::NoCors))?;
    unwilling.refused(wire::LoadErrorCode::BlockedByPolicy)?;
    let willing = secure.load(&claim(server.url("/willing"), wire::RequestMode::NoCors))?;
    willing.delivered(b"p{}")?;
    let seen = server.seen();
    let requests: Vec<(&str, &str)> = seen
        .iter()
        .map(|seen| (seen.method.as_str(), seen.path.as_str()))
        .collect();
    assert_eq!(
        requests,
        [
            ("OPTIONS", "/unwilling"),
            ("OPTIONS", "/willing"),
            ("GET", "/willing")
        ]
    );
    assert_eq!(
        seen[0]
            .headers
            .get("access-control-request-private-network"),
        Some(&"true".to_owned())
    );
    Ok(())
}

#[test]
fn a_response_is_judged_by_its_first_bytes_and_never_held_whole() -> TestResult {
    let (_own, other, mut renderer) = two_origins(|seen| {
        let text = format!("var a = 1;\n{}", "// more\n".repeat(400));
        answer("text/plain", text).then(if seen.path == "/unfinished" {
            Then::Stall
        } else {
            Then::Done
        })
    })?;
    let id = renderer.next_id()?;
    let claim = claim(other.url("/unfinished"), wire::RequestMode::NoCors);
    renderer.send(Hostile::start(&claim, id, false))?;
    assert!(matches!(
        renderer.receive()?,
        wire::NetworkToClient::Head { .. }
    ));
    assert!(matches!(
        renderer.receive()?,
        wire::NetworkToClient::Data { .. }
    ));
    Ok(())
}

#[test]
fn the_browser_chooses_how_much_it_takes_in_ahead_of_the_renderer() -> TestResult {
    let taken = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&taken);
    let (_own, other, mut renderer) = two_origins(move |_| {
        answer("text/css", vec![b' '; 64 * 1024])
            .header("Access-Control-Allow-Origin", "*")
            .then(Then::Endless(Arc::clone(&count)))
    })?;
    let id = renderer.next_id()?;
    let claim = claim(other.url("/endless"), wire::RequestMode::NoCors);
    renderer.send(Hostile::start(&claim, id, false))?;
    // Once the load is running, claims to have taken everything and reads no more.
    renderer.receive()?;
    for _ in 0..8 {
        renderer.send(wire::ClientToNetwork::Credit {
            load_id: id,
            bytes: u64::MAX,
        })?;
    }
    std::thread::sleep(Duration::from_secs(2));
    let taken = taken.load(Ordering::Relaxed);
    assert!(taken < 32 << 20, "the browser took in {taken} bytes");
    Ok(())
}

#[test]
fn a_load_id_in_use_ends_the_endpoint() -> TestResult {
    let (own, _other, mut renderer) = two_origins(|_| answer("text/plain", ""))?;
    let slow = Server::start(|_| answer("text/css", "p{}").then(Then::Stall))?;
    let id = renderer.next_id()?;
    let slow_claim = claim(slow.url("/a"), wire::RequestMode::NoCors);
    renderer.send(Hostile::start(&slow_claim, id, false))?;
    let again = claim(own.url("/again"), wire::RequestMode::NoCors);
    renderer.send(Hostile::start(&again, id, false))?;
    // Whatever the first load had already said, the channel then ends.
    loop {
        match renderer.receive() {
            Ok(_) => {}
            Err(end) => {
                assert!(!end.to_string().contains("timed out"), "still open: {end}");
                break;
            }
        }
    }
    assert!(!own.seen().iter().any(|seen| seen.path == "/again"));
    Ok(())
}

#[test]
fn a_body_that_never_arrives_holds_up_nothing_else() -> TestResult {
    let (own, _other, mut renderer) = two_origins(|_| answer("text/plain", ""))?;
    let (unwritten, keep) = std::io::pipe()?;
    let id = renderer.next_id()?;
    let mut post = claim(own.url("/post"), wire::RequestMode::SameOrigin);
    post.method = wire::HttpMethod::Post;
    let start = wire::encode_client_to_network(Hostile::start(&post, id, true))
        .map_err(|err| format!("encode: {err:?}"))?;
    renderer
        .channel
        .send_raw_with_fd(&start.bytes, std::os::fd::AsRawFd::as_raw_fd(&unwritten))?;
    let other = claim(own.url("/other"), wire::RequestMode::SameOrigin);
    renderer.load(&other)?.delivered(b"own")?;
    drop(keep);
    Ok(())
}

/// Waits until `done`, for as long as a loaded machine could need.
fn until(what: &str, mut done: impl FnMut() -> bool) -> TestResult {
    let started = std::time::Instant::now();
    while !done() {
        if started.elapsed() > Duration::from_secs(20) {
            return Err(format!("still not {what}").into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

/// A server whose responses never end, counting the clients that went.
fn watched() -> TestResult<(Server, Arc<AtomicUsize>)> {
    let gone = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&gone);
    let server = Server::start(move |_| {
        answer("text/css", "p{}")
            .header("Access-Control-Allow-Origin", "*")
            .then(Then::Watched(Arc::clone(&count)))
    })?;
    Ok((server, gone))
}

#[test]
fn a_renderer_has_only_so_many_loads_at_once_whatever_it_calls_them() -> TestResult {
    let (server, _gone) = watched()?;
    let network = network()?;
    let renderer = Arc::default();
    let document = server.url("/");
    let mut first = Hostile::open_in(&network, &document, AddressSpace::Loopback, &renderer)?;
    let mut second = Hostile::open_in(&network, &document, AddressSpace::Loopback, &renderer)?;
    let held = claim(server.url("/held"), wire::RequestMode::NoCors);
    // The first of the second document's ids are those of the first one's.
    for _ in 0..200 {
        let id = first.next_id()?;
        first.send(Hostile::start(&held, id, false))?;
    }
    // A renderer that reads nothing would stop its own endpoint.
    let mut heads = 0;
    while heads < 200 {
        heads += usize::from(matches!(
            first.receive()?,
            wire::NetworkToClient::Head { .. }
        ));
    }
    for _ in 0..3896 {
        let id = second.next_id()?;
        second.send(Hostile::start(&held, id, false))?;
    }
    let one_more = second.next_id()?;
    second.send(Hostile::start(&held, one_more, false))?;
    // All that is refused is the one past what a renderer may hold.
    loop {
        match second.receive()? {
            wire::NetworkToClient::Failed { load_id, code, .. } => {
                assert_eq!(load_id, one_more);
                assert_eq!(code, wire::LoadErrorCode::BlockedByPolicy);
                break;
            }
            wire::NetworkToClient::Head { .. } | wire::NetworkToClient::Data { .. } => {}
            other => return Err(format!("unexpected {other:?}").into()),
        }
    }
    until("256 requests", || server.seen().len() >= 256)?;
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(server.seen().len(), 256, "the rest wait their turn");
    // One ending lets the next begin, in whichever document it is.
    first.send(wire::ClientToNetwork::Cancel {
        load_id: LoadId::new(1).ok_or("no load id")?,
    })?;
    // Keep reading the second renderer's replies: its endpoint can only start
    // the waiting load once it is not blocked handing over earlier heads.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while server.seen().len() != 257 {
        if std::time::Instant::now() >= deadline {
            return Err("still not the next one started".into());
        }
        let _ = second.channel.recv_raw_within(Duration::from_millis(20));
    }
    Ok(())
}

#[test]
fn what_a_document_had_goes_when_its_endpoint_is_revoked() -> TestResult {
    let (server, gone) = watched()?;
    let mut renderer = Hostile::open(&network()?, &server.url("/"), AddressSpace::Loopback)?;
    let id = renderer.next_id()?;
    let held = claim(server.url("/held"), wire::RequestMode::NoCors);
    renderer.send(Hostile::start(&held, id, false))?;
    until("the request", || server.seen().len() == 1)?;
    drop(renderer.revoker);
    until("given up", || gone.load(Ordering::Relaxed) == 1)?;
    loop {
        if let Err(end) = renderer.channel.recv_raw_within(Duration::from_secs(10)) {
            assert!(!end.to_string().contains("timed out"), "still open: {end}");
            return Ok(());
        }
    }
}

#[test]
fn what_a_renderer_had_goes_with_it_a_body_still_unwritten_included() -> TestResult {
    let (server, gone) = watched()?;
    let mut renderer = Hostile::open(&network()?, &server.url("/"), AddressSpace::Loopback)?;
    let held = claim(server.url("/held"), wire::RequestMode::NoCors);
    let id = renderer.next_id()?;
    renderer.send(Hostile::start(&held, id, false))?;
    until("the request", || server.seen().len() == 1)?;
    let (unwritten, keep) = std::io::pipe()?;
    let id = renderer.next_id()?;
    let mut post = claim(server.url("/post"), wire::RequestMode::SameOrigin);
    post.method = wire::HttpMethod::Post;
    let start = wire::encode_client_to_network(Hostile::start(&post, id, true))
        .map_err(|err| format!("encode: {err:?}"))?;
    renderer
        .channel
        .send_raw_with_fd(&start.bytes, std::os::fd::AsRawFd::as_raw_fd(&unwritten))?;
    drop(renderer.channel);
    until("given up", || gone.load(Ordering::Relaxed) == 1)?;
    drop(keep);
    Ok(())
}

#[test]
fn a_request_body_arrives_whole_however_it_is_written() -> TestResult {
    let (own, _other, mut renderer) = two_origins(|_| answer("text/plain", ""))?;
    let (read, mut write) = std::io::pipe()?;
    let id = renderer.next_id()?;
    let mut post = claim(own.url("/post"), wire::RequestMode::SameOrigin);
    post.method = wire::HttpMethod::Post;
    let start = wire::encode_client_to_network(Hostile::start(&post, id, true))
        .map_err(|err| format!("encode: {err:?}"))?;
    renderer
        .channel
        .send_raw_with_fd(&start.bytes, std::os::fd::AsRawFd::as_raw_fd(&read))?;
    drop(read);
    // Far more than a pipe holds, with a pause in the middle.
    write.write_all(&vec![b'a'; 1 << 20])?;
    std::thread::sleep(Duration::from_millis(100));
    write.write_all(&vec![b'b'; 1 << 20])?;
    drop(write);
    loop {
        match renderer.receive()? {
            wire::NetworkToClient::End { .. } => break,
            wire::NetworkToClient::Failed { detail, .. } => return Err(detail.into()),
            _ => {}
        }
    }
    assert_eq!(own.seen()[0].received, 2 << 20);
    Ok(())
}

#[test]
fn where_a_no_cors_load_is_redirected_stays_with_the_browser() -> TestResult {
    let (own, other, mut renderer) = two_origins(|_| answer("image/png", PNG))?;
    let target = other.url("/picture?token=1");
    let away = target.clone();
    let start = Server::start(move |seen| {
        let to = if seen.path == "/first" {
            "/second".to_owned()
        } else {
            away.clone()
        };
        answer("text/plain", "")
            .status("302 Found")
            .header("Location", to)
    })?;
    let mut mine = Hostile::open(&network()?, &start.url("/"), AddressSpace::Loopback)?;
    let got = mine.load(&claim(start.url("/first"), wire::RequestMode::NoCors))?;
    got.delivered(PNG)?;
    // The redirect within the origin is told, the one out of it is not.
    assert_eq!(got.redirects, [start.url("/second")]);
    assert_eq!(got.head.ok_or("no head")?.final_url, start.url("/second"));
    // A load that starts on another origin is told nothing past its own URL.
    let got = renderer.load(&claim(own.url("/a.png"), wire::RequestMode::NoCors))?;
    assert_eq!(got.redirects, Vec::<String>::new());
    Ok(())
}
