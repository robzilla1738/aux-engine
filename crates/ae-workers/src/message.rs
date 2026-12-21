//! Structured-clone serialization for worker `postMessage`.
//!
//! Spec: WHATWG HTML §9.5 (structured clone with transfer) and §10.2.4
//! (`Worker.postMessage(message, transfer)`). The source graph is cloned and
//! transferable `ArrayBuffer`s are detached before the serialized value is
//! queued; the receiver deserializes an independent graph.

use ae_storage::{CloneError, Graph, NodeId, deserialize, serialize, structured_clone};

use crate::error::WorkerError;

pub(crate) fn encode_clone(
    source: &mut Graph,
    root: NodeId,
    transfer: &[NodeId],
) -> Result<Vec<u8>, WorkerError> {
    let (cloned, cloned_root) = structured_clone(source, root, transfer).map_err(clone_error)?;
    serialize(&cloned, cloned_root).map_err(clone_error)
}

pub(crate) fn decode_clone(bytes: &[u8]) -> Result<(Graph, NodeId), WorkerError> {
    deserialize(bytes).map_err(clone_error)
}

fn clone_error(error: CloneError) -> WorkerError {
    match error {
        CloneError::DataClone | CloneError::Corrupt => WorkerError::DataClone,
    }
}
