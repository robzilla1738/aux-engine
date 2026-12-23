//! What of a response goes to the renderer.

use ae_fetch::HeaderList;
use ae_ipc_schema::generated::loader as wire;
use ae_net::mime::MimeType;
use ae_net::orb::{self, HeadVerdict, OpaqueResponse, SNIFF_BYTES, StartVerdict};
use ae_net::service::{LoadEvent, ResponseHead};

use super::load::{Load, Running, Stop};
use super::locked;

/// Headers an opaque response keeps: what decoding and type checks read.
const OPAQUE_HEADERS: [&str; 4] = [
    "content-type",
    "content-length",
    "content-range",
    "x-content-type-options",
];

impl Load {
    /// Hands over a response the CORS protocol let through, with the headers it
    /// left.
    pub(super) fn deliver(
        &self,
        running: &Running,
        head: ResponseHead,
        response_type: &str,
        headers: HeaderList,
    ) -> Result<(), Stop> {
        let response_type = if response_type == "cors" {
            wire::ResponseType::Cors
        } else {
            wire::ResponseType::Basic
        };
        self.send_head(head_to_wire(head, response_type, headers))?;
        self.stream(running, &[])
    }

    /// Spec: WHATWG Fetch §2.2.6 (opaque-redirect filtered response).
    pub(super) fn deliver_opaque_redirect(&self, url: String) -> Result<(), Stop> {
        self.send_head(wire::ResponseHead {
            status: 0,
            status_text: String::new(),
            response_type: wire::ResponseType::OpaqueRedirect,
            headers: Vec::new(),
            final_url: url,
            mime_type: String::new(),
            content_length: None,
            from_cache: false,
            cors_exposed: false,
        })?;
        self.send_end(0)
    }

    /// Hands over an opaque response only if opaque-response blocking lets it
    /// through. A blocked one fails an element's load; a script's `fetch()`,
    /// which could read nothing either way, gets an empty one instead, so that
    /// a beacon to a server that answers with data still counts as sent.
    pub(super) fn deliver_opaque(
        &self,
        running: &Running,
        head: &ResponseHead,
        from_script: bool,
    ) -> Result<(), Stop> {
        match self.send_if_usable(running, head) {
            Err(stop) if from_script && stop.is_blocked_response() => {
                self.send_empty_opaque(head.url.clone())
            }
            other => other,
        }
    }

    /// An opaque response with nothing of the original in it but where it came
    /// from: not its status, headers, length or body.
    fn send_empty_opaque(&self, url: String) -> Result<(), Stop> {
        self.send_head(wire::ResponseHead {
            status: 200,
            status_text: String::new(),
            response_type: wire::ResponseType::Opaque,
            headers: Vec::new(),
            final_url: url,
            mime_type: String::new(),
            content_length: None,
            from_cache: false,
            cors_exposed: false,
        })?;
        self.send_end(0)
    }

    /// Sends the response if opaque-response blocking allows it, holding it
    /// until that is known.
    fn send_if_usable(&self, running: &Running, head: &ResponseHead) -> Result<(), Stop> {
        let blocked = || {
            let _ = self.context.network.cancel(running.id);
            Stop::new(
                wire::LoadErrorCode::BlockedByOrb,
                "blocked by opaque-response blocking",
            )
        };
        let response = OpaqueResponse::new(head.status, &head.headers);
        let mut buffer = Vec::new();
        match response.on_head() {
            HeadVerdict::Allow => {}
            HeadVerdict::Block => return Err(blocked()),
            HeadVerdict::Sniff => {
                let complete = self.hold(running, &mut buffer, SNIFF_BYTES)?;
                let known = locked(&self.context.media).contains(&head.url);
                let start = &buffer[..buffer.len().min(SNIFF_BYTES)];
                match response.on_start(start, known) {
                    StartVerdict::Allow => {}
                    StartVerdict::Media => {
                        locked(&self.context.media).insert(head.url.clone());
                    }
                    StartVerdict::Block => return Err(blocked()),
                    StartVerdict::NeedsBody => {
                        if !complete {
                            self.hold(running, &mut buffer, usize::MAX)?;
                        }
                        if !orb::is_script(&buffer) {
                            return Err(blocked());
                        }
                        self.send_head(opaque_head(head))?;
                        let total = self.send_data(&buffer)?;
                        return self.send_end(total);
                    }
                }
                if complete {
                    self.send_head(opaque_head(head))?;
                    let total = self.send_data(&buffer)?;
                    return self.send_end(total);
                }
            }
        }
        self.send_head(opaque_head(head))?;
        self.stream(running, &buffer)
    }

    /// Reads the body into `buffer` until it has `enough`, and says whether that
    /// was all of it.
    fn hold(&self, running: &Running, buffer: &mut Vec<u8>, enough: usize) -> Result<bool, Stop> {
        while buffer.len() < enough {
            match running.events.recv() {
                Ok(LoadEvent::Data { chunk, .. }) => {
                    let _ = self.context.network.credit(running.id, chunk.len());
                    buffer.extend_from_slice(&chunk);
                }
                Ok(LoadEvent::End { .. }) => return Ok(true),
                Ok(LoadEvent::Failed { error, .. }) => return Err(Stop::network(&error)),
                Ok(LoadEvent::Redirect { .. } | LoadEvent::Head { .. }) => {}
                Err(_) => return Err(lost()),
            }
        }
        Ok(false)
    }

    /// Sends what was buffer and then the rest of the body as it arrives.
    fn stream(&self, running: &Running, buffer: &[u8]) -> Result<(), Stop> {
        let mut total = self.send_data(buffer)?;
        loop {
            match running.events.recv() {
                Ok(LoadEvent::Data { chunk, .. }) => total += self.send_data(&chunk)?,
                Ok(LoadEvent::End { .. }) => return self.send_end(total),
                Ok(LoadEvent::Failed { error, .. }) => return Err(Stop::network(&error)),
                Ok(LoadEvent::Redirect { .. } | LoadEvent::Head { .. }) => {}
                Err(_) => return Err(lost()),
            }
        }
    }

    fn send(&self, message: wire::NetworkToClient) -> Result<(), Stop> {
        self.context.send(message).map_err(|err| {
            // The renderer is gone; nothing more will be read.
            self.control.cancel(&self.context.network);
            Stop::new(wire::LoadErrorCode::Cancelled, err.to_string())
        })
    }

    fn send_head(&self, head: wire::ResponseHead) -> Result<(), Stop> {
        self.send(wire::NetworkToClient::Head {
            load_id: self.id,
            head,
            body_pipe: None,
        })
    }

    fn send_data(&self, bytes: &[u8]) -> Result<u64, Stop> {
        for part in bytes.chunks(wire::MAX_INLINE_CHUNK_BYTES) {
            self.send(wire::NetworkToClient::Data {
                load_id: self.id,
                bytes: part.to_vec(),
            })?;
        }
        Ok(bytes.len() as u64)
    }

    fn send_end(&self, total_bytes: u64) -> Result<(), Stop> {
        self.send(wire::NetworkToClient::End {
            load_id: self.id,
            total_bytes,
        })
    }
}

fn lost() -> Stop {
    Stop::new(
        wire::LoadErrorCode::Cancelled,
        "the network service stopped",
    )
}

fn opaque_head(head: &ResponseHead) -> wire::ResponseHead {
    let headers = head
        .headers
        .iter()
        .filter(|(name, _)| OPAQUE_HEADERS.contains(&name.as_str()))
        .map(|(name, value)| {
            let value = value.as_bytes().iter().copied().map(char::from).collect();
            (name.as_str().to_owned(), value)
        })
        .collect();
    head_to_wire(head.clone(), wire::ResponseType::Opaque, headers)
}

fn head_to_wire(
    head: ResponseHead,
    response_type: wire::ResponseType,
    visible: HeaderList,
) -> wire::ResponseHead {
    let mut mime_type = String::new();
    let mut content_length = None;
    let mut headers = Vec::new();
    for (name, value) in visible {
        match name.as_str() {
            "content-type" => {
                mime_type = MimeType::parse(&value)
                    .map(|mime| mime.essence())
                    .unwrap_or_default();
            }
            "content-length" => content_length = value.trim().parse().ok(),
            _ => {}
        }
        // A cookie belongs to the jar in this process, never to a script.
        // Spec: WHATWG Fetch §2.2.2 (forbidden response-header name).
        let cookie = matches!(name.as_str(), "set-cookie" | "set-cookie2");
        if !cookie
            && headers.len() < wire::MAX_HEADERS
            && value.len() <= wire::MAX_HEADER_VALUE_BYTES
        {
            headers.push(wire::Header { name, value });
        }
    }
    wire::ResponseHead {
        status: head.status,
        status_text: head.status_text.chars().take(64).collect(),
        response_type,
        headers,
        final_url: head.url,
        mime_type,
        content_length,
        from_cache: head.from_cache,
        cors_exposed: response_type == wire::ResponseType::Cors,
    }
}
