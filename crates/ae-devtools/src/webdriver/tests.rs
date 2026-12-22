//! Unit and loopback HTTP + WebSocket tests for the WebDriver Classic & BiDi server.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use ae_net::realtime::{WsDecoder, WsOpcode, encode_ws_frame, websocket_key};

use crate::json;

use super::server::start;
use super::{
    CookieRecord, ELEMENT_KEY, ElementRect, WebDriverBackend, WebDriverError, WebDriverServerState,
    WindowRect,
};

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Default)]
struct MockBackend {
    url: String,
    history: Vec<String>,
    hist_idx: usize,
    title: String,
    input_val: String,
    clicked: usize,
    rect: WindowRect,
    cookies: Vec<CookieRecord>,
}

impl MockBackend {
    fn new() -> Self {
        Self {
            url: "about:blank".to_owned(),
            history: vec!["about:blank".to_owned()],
            hist_idx: 0,
            title: "Mock".to_owned(),
            input_val: String::new(),
            clicked: 0,
            rect: WindowRect::default(),
            cookies: Vec::new(),
        }
    }
}

impl WebDriverBackend for MockBackend {
    fn navigate(&mut self, url: &str) -> Result<(), WebDriverError> {
        self.history.truncate(self.hist_idx + 1);
        self.history.push(url.to_owned());
        self.hist_idx = self.history.len() - 1;
        url.clone_into(&mut self.url);
        self.title = format!("Title:{url}");
        Ok(())
    }
    fn current_url(&self) -> String {
        self.url.clone()
    }
    fn title(&self) -> String {
        self.title.clone()
    }
    fn page_source(&self) -> String {
        format!(
            "<html><title>{}</title><input value=\"{}\"></html>",
            self.title, self.input_val
        )
    }
    fn back(&mut self) -> Result<(), WebDriverError> {
        if self.hist_idx > 0 {
            self.hist_idx -= 1;
            self.history[self.hist_idx].clone_into(&mut self.url);
        }
        Ok(())
    }
    fn forward(&mut self) -> Result<(), WebDriverError> {
        if self.hist_idx + 1 < self.history.len() {
            self.hist_idx += 1;
            self.history[self.hist_idx].clone_into(&mut self.url);
        }
        Ok(())
    }
    fn refresh(&mut self) -> Result<(), WebDriverError> {
        Ok(())
    }
    fn execute_script(&mut self, script: &str, _args_json: &str) -> Result<String, WebDriverError> {
        if script.contains("1 + 2") || script.contains("1+2") {
            return Ok("3".to_owned());
        }
        if script.contains("clicked") {
            return Ok(self.clicked.to_string());
        }
        Ok(json::stringify(&json::Json::string(&self.input_val)))
    }
    fn find_element(
        &mut self,
        using: &str,
        value: &str,
        _root: Option<&str>,
    ) -> Result<String, WebDriverError> {
        if using != "css selector" {
            return Err(WebDriverError::invalid_argument("unsupported locator"));
        }
        if value == "#btn" {
            return Ok("el-btn".to_owned());
        }
        if value == "#inp" {
            return Ok("el-inp".to_owned());
        }
        Err(WebDriverError::no_such_element(format!("missing {value}")))
    }
    fn find_elements(
        &mut self,
        using: &str,
        value: &str,
        root: Option<&str>,
    ) -> Result<Vec<String>, WebDriverError> {
        match self.find_element(using, value, root) {
            Ok(id) => Ok(vec![id]),
            Err(e) if e.error == "no such element" => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }
    fn active_element(&mut self) -> Result<String, WebDriverError> {
        Ok("el-inp".to_owned())
    }
    fn element_text(&mut self, id: &str) -> Result<String, WebDriverError> {
        match id {
            "el-btn" => Ok("Submit".to_owned()),
            "el-inp" => Ok(self.input_val.clone()),
            _ => Err(WebDriverError::no_such_element(id)),
        }
    }
    fn element_tag_name(&mut self, id: &str) -> Result<String, WebDriverError> {
        match id {
            "el-btn" => Ok("button".to_owned()),
            "el-inp" => Ok("input".to_owned()),
            _ => Err(WebDriverError::no_such_element(id)),
        }
    }
    fn element_attribute(
        &mut self,
        id: &str,
        name: &str,
    ) -> Result<Option<String>, WebDriverError> {
        if id == "el-btn" && name == "id" {
            return Ok(Some("btn".to_owned()));
        }
        Ok(None)
    }
    fn element_property(&mut self, id: &str, name: &str) -> Result<String, WebDriverError> {
        if id == "el-inp" && name == "value" {
            return Ok(json::stringify(&json::Json::string(&self.input_val)));
        }
        Ok("null".to_owned())
    }
    fn element_css_value(&mut self, _id: &str, name: &str) -> Result<String, WebDriverError> {
        if name == "display" {
            return Ok("block".to_owned());
        }
        Ok(String::new())
    }
    fn element_enabled(&mut self, _id: &str) -> Result<bool, WebDriverError> {
        Ok(true)
    }
    fn element_selected(&mut self, _id: &str) -> Result<bool, WebDriverError> {
        Ok(false)
    }
    fn element_rect(&mut self, _id: &str) -> Result<ElementRect, WebDriverError> {
        Ok(ElementRect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 32.0,
        })
    }
    fn element_click(&mut self, id: &str) -> Result<(), WebDriverError> {
        if id != "el-btn" {
            return Err(WebDriverError::no_such_element(id));
        }
        self.clicked += 1;
        Ok(())
    }
    fn element_clear(&mut self, id: &str) -> Result<(), WebDriverError> {
        if id != "el-inp" {
            return Err(WebDriverError::no_such_element(id));
        }
        self.input_val.clear();
        Ok(())
    }
    fn element_send_keys(&mut self, id: &str, text: &str) -> Result<(), WebDriverError> {
        if id != "el-inp" {
            return Err(WebDriverError::no_such_element(id));
        }
        self.input_val.push_str(text);
        Ok(())
    }
    fn window_rect(&self) -> WindowRect {
        self.rect
    }
    fn set_window_rect(&mut self, rect: WindowRect) -> Result<WindowRect, WebDriverError> {
        self.rect = rect;
        Ok(rect)
    }
    fn cookies(&mut self) -> Vec<CookieRecord> {
        self.cookies.clone()
    }
    fn add_cookie(&mut self, cookie: CookieRecord) -> Result<(), WebDriverError> {
        self.cookies.retain(|c| c.name != cookie.name);
        self.cookies.push(cookie);
        Ok(())
    }
    fn delete_cookie(&mut self, name: &str) -> Result<(), WebDriverError> {
        self.cookies.retain(|c| c.name != name);
        Ok(())
    }
    fn delete_all_cookies(&mut self) {
        self.cookies.clear();
    }
    fn take_screenshot_png(&mut self) -> Result<Vec<u8>, WebDriverError> {
        Ok(vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
    }
}

fn http_req(addr: SocketAddr, method: &str, path: &str, body: &str) -> TestResult<(u16, String)> {
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let wire = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(wire.as_bytes())?;
    stream.flush()?;
    let mut raw = String::new();
    stream.read_to_string(&mut raw)?;
    let (head, resp_body) = raw.split_once("\r\n\r\n").ok_or("missing HTTP separator")?;
    let status_line = head.lines().next().ok_or("missing status line")?;
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or("missing status code")?
        .parse()?;
    Ok((code, resp_body.to_owned()))
}

#[test]
#[allow(clippy::too_many_lines)]
fn classic_http_session_elements_cookies_and_errors() -> TestResult<()> {
    let state = WebDriverServerState::new(
        Box::new(|| Ok(Box::new(MockBackend::new()))),
        "aux",
        "0.1.0",
        "127.0.0.1:0",
    );
    let server = start("127.0.0.1:0".parse()?, state)?;
    let addr = server.local_addr();

    let (code, body) = http_req(addr, "GET", "/status", "")?;
    assert_eq!(code, 200);
    assert!(body.contains("\"ready\":true"));

    let (code, body) = http_req(addr, "GET", "/session/missing/url", "")?;
    assert_eq!(code, 404);
    assert!(body.contains("invalid session id"));

    let (code, body) = http_req(
        addr,
        "POST",
        "/session",
        r#"{"capabilities":{"alwaysMatch":{"webSocketUrl":true}}}"#,
    )?;
    assert_eq!(code, 200);
    let parsed = json::parse(&body)?;
    let sid = parsed
        .field("value")
        .and_then(|v| v.field("sessionId"))
        .and_then(json::Json::as_str)
        .ok_or("missing sessionId")?
        .to_owned();
    let ws_url = parsed
        .field("value")
        .and_then(|v| v.field("capabilities"))
        .and_then(|v| v.field("webSocketUrl"))
        .and_then(json::Json::as_str)
        .ok_or("missing webSocketUrl")?;
    assert!(ws_url.starts_with("ws://"));

    assert_eq!(
        http_req(addr, "GET", &format!("/session/{sid}/title"), "")?.0,
        200
    );
    assert_eq!(
        http_req(addr, "POST", &format!("/session/{sid}/title"), "")?.0,
        405
    );
    assert_eq!(
        http_req(addr, "GET", &format!("/session/{sid}/alert/text"), "")?.0,
        404
    );

    let (c, _) = http_req(
        addr,
        "POST",
        &format!("/session/{sid}/url"),
        r#"{"url":"https://example.test/"}"#,
    )?;
    assert_eq!(c, 200);
    let (c, u) = http_req(addr, "GET", &format!("/session/{sid}/url"), "")?;
    assert_eq!(c, 200);
    assert!(u.contains("https://example.test/"));

    let (c, el_body) = http_req(
        addr,
        "POST",
        &format!("/session/{sid}/element"),
        r##"{"using":"css selector","value":"#btn"}"##,
    )?;
    assert_eq!(c, 200);
    let el_id = json::parse(&el_body)?
        .field("value")
        .and_then(|v| v.field(ELEMENT_KEY))
        .and_then(json::Json::as_str)
        .ok_or("missing element key")?
        .to_owned();
    assert_eq!(
        http_req(
            addr,
            "POST",
            &format!("/session/{sid}/element/{el_id}/click"),
            "{}"
        )?
        .0,
        200
    );
    let (c, miss) = http_req(
        addr,
        "POST",
        &format!("/session/{sid}/element"),
        r##"{"using":"css selector","value":"#nope"}"##,
    )?;
    assert_eq!(c, 404);
    assert!(miss.contains("no such element"));

    let (c, res) = http_req(
        addr,
        "POST",
        &format!("/session/{sid}/execute/sync"),
        r#"{"script":"return 1 + 2;","args":[]}"#,
    )?;
    assert_eq!(c, 200);
    assert!(res.contains("\"value\":3"));

    assert_eq!(
        http_req(
            addr,
            "POST",
            &format!("/session/{sid}/cookie"),
            r#"{"cookie":{"name":"sid","value":"abc","path":"/"}}"#,
        )?
        .0,
        200
    );
    let (c, ck) = http_req(addr, "GET", &format!("/session/{sid}/cookie/sid"), "")?;
    assert_eq!(c, 200);
    assert!(ck.contains("\"value\":\"abc\"") || ck.contains("\"abc\""));

    let (c, shot) = http_req(addr, "GET", &format!("/session/{sid}/screenshot"), "")?;
    assert_eq!(c, 200);
    assert!(shot.contains("iVBORw0KGgo="));

    assert_eq!(
        http_req(addr, "DELETE", &format!("/session/{sid}"), "")?.0,
        200
    );
    assert_eq!(
        http_req(addr, "GET", &format!("/session/{sid}/url"), "")?.0,
        404
    );
    server.shutdown();
    Ok(())
}

#[test]
fn bidi_websocket_navigates_emits_events_and_evaluates_script() -> TestResult<()> {
    let state = WebDriverServerState::new(
        Box::new(|| Ok(Box::new(MockBackend::new()))),
        "aux",
        "0.1.0",
        "127.0.0.1:0",
    );
    let server = start("127.0.0.1:0".parse()?, state)?;
    let addr = server.local_addr();

    let (_, created) = http_req(
        addr,
        "POST",
        "/session",
        r#"{"capabilities":{"alwaysMatch":{"webSocketUrl":true}}}"#,
    )?;
    let sid = json::parse(&created)?
        .field("value")
        .and_then(|v| v.field("sessionId"))
        .and_then(json::Json::as_str)
        .ok_or("missing sessionId")?
        .to_owned();

    let mut ws = TcpStream::connect(addr)?;
    ws.set_read_timeout(Some(Duration::from_secs(5)))?;
    let key = websocket_key([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
    let req = format!(
        "GET /session/{sid} HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    ws.write_all(req.as_bytes())?;
    ws.flush()?;
    let mut resp = [0u8; 1024];
    let n = ws.read(&mut resp)?;
    let hdr = std::str::from_utf8(&resp[..n])?;
    assert!(
        hdr.starts_with("HTTP/1.1 101"),
        "unexpected WS reply: {hdr}"
    );

    let mut decoder = WsDecoder::default();
    let send_recv = |ws: &mut TcpStream,
                     decoder: &mut WsDecoder,
                     msg: &str,
                     expect: usize|
     -> TestResult<Vec<String>> {
        let frame = encode_ws_frame(true, WsOpcode::Text, msg.as_bytes(), Some([9, 8, 7, 6]));
        ws.write_all(&frame)?;
        ws.flush()?;
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        while out.len() < expect {
            let m = ws.read(&mut buf)?;
            for f in decoder.push(&buf[..m])? {
                if f.opcode == WsOpcode::Text {
                    out.push(String::from_utf8(f.payload)?);
                }
            }
        }
        Ok(out)
    };

    let sub = send_recv(
        &mut ws,
        &mut decoder,
        r#"{"id":1,"method":"session.subscribe","params":{"events":["browsingContext.load"]}}"#,
        1,
    )?;
    assert!(sub[0].contains("\"type\":\"success\""));

    let nav = send_recv(
        &mut ws,
        &mut decoder,
        r#"{"id":2,"method":"browsingContext.navigate","params":{"url":"https://bidi.test/"}}"#,
        2,
    )?;
    assert!(nav.iter().any(|m| m.contains("browsingContext.load")));
    assert!(
        nav.iter()
            .any(|m| m.contains("\"id\":2") && m.contains("bidi.test"))
    );

    let eval = send_recv(
        &mut ws,
        &mut decoder,
        r#"{"id":3,"method":"script.evaluate","params":{"expression":"1 + 2"}}"#,
        1,
    )?;
    assert!(eval[0].contains("\"value\":3"));

    // Classic HTTP must remain responsive while BiDi WebSocket is still open.
    let (code, url_body) = http_req(addr, "GET", &format!("/session/{sid}/url"), "")?;
    assert_eq!(code, 200);
    assert!(url_body.contains("bidi.test"));

    let close = encode_ws_frame(true, WsOpcode::Close, &[], Some([1, 2, 3, 4]));
    ws.write_all(&close)?;
    server.shutdown();
    Ok(())
}
