#![forbid(unsafe_code)]
//! The rules of the Fetch standard that need no I/O, shared by everything that
//! performs a fetch: the script engine for a host that only moves bytes, and
//! the browser process for a sandboxed renderer.
//!
//! Spec: WHATWG Fetch; Aux Engine SPEC §6 (networking).

mod headers;
mod protocol;
mod records;

pub use headers::{
    is_bad_port, is_cors_safelisted_method, is_cors_safelisted_request_header,
    is_forbidden_request_header, is_no_cors_safelisted_request_header, is_valid_header_name,
    parse_simple_mime_essence,
};
pub use protocol::{
    FetchHopState, HeadDecision, HopPlan, evaluate_delegated_head, evaluate_fetch_head,
    prepare_delegated_hop, prepare_fetch_hop, verify_cors_preflight, verify_cors_response,
};
pub use records::{HeaderList, HostFetchHead, HostFetchRequest, HostFetchResponse, ResponseType};
