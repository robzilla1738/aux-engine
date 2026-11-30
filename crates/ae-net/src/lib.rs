#![forbid(unsafe_code)]
// Pedantic design-opinion allowances: spec-faithful types legitimately carry many
// boolean attributes (RFC 6265bis cookie attributes) and long parameter bundles are
// already factored into context structs where practical. All correctness-critical
// lints (unwrap/panic/todo/unsafe) remain fully enforced.
#![allow(
    clippy::struct_excessive_bools,
    clippy::doc_markdown,
    clippy::missing_errors_doc,
    clippy::similar_names,
    clippy::too_many_arguments,
    clippy::match_same_arms,
    clippy::manual_is_multiple_of,
    clippy::if_same_then_else,
    clippy::bool_to_int_with_if,
    clippy::needless_pass_by_value,
    clippy::chunks_exact_to_as_chunks,
    clippy::unused_self,
    clippy::while_let_loop,
    clippy::let_and_return,
    clippy::decimal_bitwise_operands,
    clippy::items_after_statements,
    clippy::format_push_string,
    clippy::useless_conversion,
    clippy::nonminimal_bool,
    clippy::assigning_clones,
    clippy::cast_lossless,
    clippy::redundant_closure,
    clippy::collapsible_if,
    clippy::len_zero,
    clippy::semicolon_if_nothing_returned
)]

//! Tier 0 clean-room networking stack for Aux Engine.
//!
//! `ae-net` implements partitioned HTTP/1.1, clean-room HTTP/2 and HTTP/3 protocol
//! machinery, security policies, cache/cookie partitioning, realtime protocols, and
//! proxy codecs without coupling the engine to a browser shell. All protocol input is
//! treated as hostile: parsers are incremental, bounded, total, and return structured
//! errors instead of panicking.
//!
//! Spec: Aux Engine SPEC §6 (Networking, Security Policies, and Speculative Loading).

pub mod cache;
pub mod client;
pub mod cookie_date;
pub mod cookies;
pub mod dns;
pub mod h2;
pub mod h3;
pub mod headers;
pub mod hpack;
pub mod hpack_huffman;
mod hpack_huffman_table;
pub mod http1;
pub mod partition;
pub mod proxy;
pub mod qpack_dyn;
pub mod quic;
pub mod realtime;
pub mod reputation;
pub mod security;
#[cfg(test)]
mod test_tls_fixture;
pub mod tls;
#[cfg(test)]
mod tls_loopback_tests;
pub mod ua;
pub mod webtransport;

pub use h2::{ExtensiblePriority, H2Connection, H2Error, H2Event, H2Frame, H2Role};
pub use headers::{HeaderError, HeaderName, HeaderValue, Headers, is_tchar};
pub use hpack::{HpackDecoder, HpackEncoder, HpackError, HpackField};
pub use http1::{
    BodyFraming, ChunkedDecoder, ChunkedOutput, Http1ConnectionPool, Http1Error, Http1Reader,
    HttpVersion, RequestHead, Response, ResponseHead, encode_chunked_body, parse_request_head,
    parse_response_head, read_response, read_response_from, request_head, response_body_framing,
    serialize_request_head, serialize_response_head, write_request,
};
pub use partition::{ConnectionKey, NetworkPartitionKey};
