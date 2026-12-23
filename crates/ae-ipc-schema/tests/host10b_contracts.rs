//! Contract, ownership, streaming-pipe, and §4.5 cap-removal tests for `HOST-10b` interfaces.
//!
//! Spec: Aux Engine SPEC §4 (Capability-Based IPC).

use ae_ipc_schema::WireError;
use ae_ipc_schema::generated::a11y::{
    self, A11yAction, A11yNodeData, A11yReqId, FocusStopEntry, HostToRenderer as A11yHost,
    LivePoliteness, RendererToHost as A11yRenderer, SnapshotId, TreePipeHandle,
};
use ae_ipc_schema::generated::clipboard::{
    self, ClipErrorCode, ClipItem, ClipReqId, HostToRenderer as ClipHost, PayloadPipeHandle,
    RendererToHost as ClipRenderer,
};
use ae_ipc_schema::generated::control::{
    self, A11yEndpointHandle, ControlFocusStop, DocumentPipeHandle, FindMatch, FormBodyPipeHandle,
    FrameEndpointHandle, InputEndpointHandle, KernelToRenderer as CtrlKernel, LoaderEndpointHandle,
    RendererToKernel as CtrlRenderer, RequestId, ResultPipeHandle, SiteCapabilities,
    StorageEndpointHandle,
};
use ae_ipc_schema::generated::dev_tools::{
    self, AttachEndpointHandle, BrokerToTarget, CommandId, DevToolsErrorCode, ProtocolFlavor,
    SessionId, SessionPipeHandle, TargetToBroker,
};
use ae_ipc_schema::generated::dialogs::{
    self, DialogId, FileHandle, HostToRenderer as DlgHost, SelectedFile,
};
use ae_ipc_schema::generated::extensions::{
    self, ExtHeader, ExtReqId, ExtensionEndpointHandle, ExtensionToKernel, InterceptAction,
    InterceptId, KernelToExtension, MessagePortHandle, NativePortHandle,
};
use ae_ipc_schema::generated::gpu::{
    self, ClientToGpu, CommandRingHandle, GpuApi, GpuContextId, GpuFenceHandle, GpuResourceId,
    GpuToClient, SharedSurfaceHandle, SubmissionSeq,
};
use ae_ipc_schema::generated::permissions::{
    self, HostToRenderer as PermHost, PermReqId, PermSubId, PermissionName, PermissionState,
    RendererToHost as PermRenderer,
};
use ae_ipc_schema::generated::storage::{
    self, BlobPipeHandle, BucketId, ClientToStorage, Durability, KvEntry, StorageReqId,
    StorageToClient, StoreEndpointHandle, StoreKind, TxId, WriteOp,
};
use ae_ipc_schema::generated::types::{
    FrameSeq, NavId, PixelFormat, ProcessId, StoragePartitionId, TaskId, ViewId,
};

fn nz<T>(opt: Option<T>) -> Result<T, WireError> {
    opt.ok_or(WireError::InvalidDomainValue)
}

#[derive(Default)]
struct StorageSink {
    buckets: usize,
    puts: usize,
}

impl storage::ClientToStorageHandler for StorageSink {
    type Error = WireError;
    fn on_open_bucket(
        &mut self,
        _req_id: StorageReqId,
        _name: String,
        _durability: Durability,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn on_get(
        &mut self,
        _req_id: StorageReqId,
        _kind: StoreKind,
        _store: String,
        _key: Vec<u8>,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn on_put(
        &mut self,
        _req_id: StorageReqId,
        _kind: StoreKind,
        _store: String,
        _key: Vec<u8>,
        _value: Vec<u8>,
        blob_pipe: Option<BlobPipeHandle>,
        _durability: Durability,
    ) -> Result<(), Self::Error> {
        assert!(blob_pipe.is_some());
        self.puts += 1;
        Ok(())
    }
    fn on_commit_write_set(
        &mut self,
        _req_id: StorageReqId,
        _tx_id: TxId,
        _kind: StoreKind,
        _store: String,
        _ops: Vec<WriteOp>,
        _durability: Durability,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn on_delete(
        &mut self,
        _req_id: StorageReqId,
        _kind: StoreKind,
        _store: String,
        _key: Vec<u8>,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn on_scan(
        &mut self,
        _req_id: StorageReqId,
        _kind: StoreKind,
        _store: String,
        _start_key: Vec<u8>,
        _end_key: Vec<u8>,
        _credit: u32,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn on_get_quota(&mut self, _req_id: StorageReqId) -> Result<(), Self::Error> {
        Ok(())
    }
    fn on_persist(&mut self, _req_id: StorageReqId) -> Result<(), Self::Error> {
        Ok(())
    }
    fn on_credit(&mut self, _req_id: StorageReqId, _amount: u64) -> Result<(), Self::Error> {
        Ok(())
    }
    fn on_idb(
        &mut self,
        _req_id: StorageReqId,
        _page: u64,
        _chunk: Vec<u8>,
        _last: bool,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn on_idb_more(&mut self, _req_id: StorageReqId) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl storage::StorageToClientHandler for StorageSink {
    type Error = WireError;
    fn on_bucket_opened(
        &mut self,
        _req_id: StorageReqId,
        _bucket_id: BucketId,
        endpoint: StoreEndpointHandle,
    ) -> Result<(), Self::Error> {
        assert!(endpoint.raw() > 0);
        self.buckets += 1;
        Ok(())
    }
    fn on_value(
        &mut self,
        _req_id: StorageReqId,
        _found: bool,
        _bytes: Vec<u8>,
        _total_len: u64,
        _blob_pipe: Option<BlobPipeHandle>,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn on_ack(&mut self, _req_id: StorageReqId, _commit_seq: u64) -> Result<(), Self::Error> {
        Ok(())
    }
    fn on_scan_batch(
        &mut self,
        _req_id: StorageReqId,
        _entries: Vec<KvEntry>,
        _done: bool,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn on_quota(
        &mut self,
        _req_id: StorageReqId,
        _info: storage::QuotaInfo,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn on_failed(
        &mut self,
        _req_id: StorageReqId,
        _code: storage::StorageErrorCode,
        _detail: String,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn on_idb_events(
        &mut self,
        _req_id: StorageReqId,
        _chunk: Vec<u8>,
        _last: bool,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[test]
fn storage_dispatches_scoped_endpoint_and_blob_pipe() -> Result<(), WireError> {
    let req_id = nz(StorageReqId::new(1))?;
    let put = storage::encode_client_to_storage(ClientToStorage::Put {
        req_id,
        kind: StoreKind::Opfs,
        store: "assets".to_owned(),
        key: b"video.mp4".to_vec(),
        value: Vec::new(),
        blob_pipe: Some(nz(BlobPipeHandle::new(17))?),
        durability: Durability::Strict,
    })?;
    let mut sink = StorageSink::default();
    storage::dispatch_client_to_storage(&mut sink, &put.bytes, &put.handles)?;
    assert_eq!(sink.puts, 1);

    let opened = storage::encode_storage_to_client(StorageToClient::BucketOpened {
        req_id,
        bucket_id: nz(BucketId::new(3))?,
        endpoint: nz(StoreEndpointHandle::new(29))?,
    })?;
    storage::dispatch_storage_to_client(&mut sink, &opened.bytes, &opened.handles)?;
    assert_eq!(sink.buckets, 1);
    assert!(
        storage::trace_storage_to_client(&opened.bytes, &opened.handles)?
            .contains("StoreEndpointHandle:29")
    );
    Ok(())
}

#[test]
fn a11y_streams_beyond_legacy_node_text_and_focus_caps() -> Result<(), WireError> {
    let req_id = nz(A11yReqId::new(1))?;
    let snapshot_id = nz(SnapshotId::new(2))?;
    let view = nz(ViewId::new(1))?;
    let nav = NavId::new(1);

    let begin = a11y::encode_renderer_to_host(A11yRenderer::SnapshotBegin {
        req_id,
        snapshot_id,
        view,
        nav,
        pipe: Some(nz(TreePipeHandle::new(41))?),
    })?;
    assert_eq!(begin.handles, vec![41]);

    // 3 batches x 512 nodes = 1,536 nodes (> legacy 1,024 cap), text > 256 bytes.
    let long_name = "accessible ".repeat(40);
    assert!(long_name.len() > 256);
    let mut total = 0usize;
    for batch in 0..3u64 {
        let nodes: Vec<A11yNodeData> = (0..512u64)
            .map(|i| A11yNodeData {
                node_id: batch * 512 + i + 1,
                parent_id: 0,
                role: "button".to_owned(),
                level: 0,
                name: long_name.clone(),
                description: String::new(),
                value: String::new(),
                dom_id: String::new(),
                dom_handle: i + 1,
                focused: false,
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 10.0,
            })
            .collect();
        let enc = a11y::encode_renderer_to_host(A11yRenderer::NodeBatch {
            req_id,
            snapshot_id,
            nodes,
        })?;
        let dec = a11y::decode_renderer_to_host(&enc.bytes, &enc.handles)?;
        if let A11yRenderer::NodeBatch { nodes, .. } = dec {
            assert_eq!(nodes[0].name.len(), long_name.len());
            total += nodes.len();
        } else {
            return Err(WireError::InvalidDomainValue);
        }
    }
    assert_eq!(total, 1536);

    // 2 batches x 512 stops = 1,024 focus stops (> legacy 512 cap).
    let mut stop_total = 0usize;
    for done in [false, true] {
        let stops = (0..512u64)
            .map(|i| FocusStopEntry {
                id: i + 1,
                dom_handle: i + 1,
                label: "a#x".to_owned(),
            })
            .collect();
        let enc = a11y::encode_renderer_to_host(A11yRenderer::FocusStopsBatch {
            req_id,
            stops,
            done,
        })?;
        if let A11yRenderer::FocusStopsBatch { stops, .. } =
            a11y::decode_renderer_to_host(&enc.bytes, &enc.handles)?
        {
            stop_total += stops.len();
        } else {
            return Err(WireError::InvalidDomainValue);
        }
    }
    assert_eq!(stop_total, 1024);

    let act = a11y::encode_host_to_renderer(&A11yHost::PerformAction {
        req_id,
        view,
        nav,
        dom_handle: 5,
        action: A11yAction::SetValue,
        text_value: long_name,
    })?;
    assert!(a11y::trace_host_to_renderer(&act.bytes, &act.handles)?.contains("SetValue"));
    let ann = a11y::encode_renderer_to_host(A11yRenderer::Announce {
        view,
        politeness: LivePoliteness::Assertive,
        text: "saved".to_owned(),
    })?;
    assert!(a11y::trace_renderer_to_host(&ann.bytes, &ann.handles)?.contains("Assertive"));
    Ok(())
}

#[test]
fn control_grants_capabilities_and_removes_legacy_caps() -> Result<(), WireError> {
    let assign = control::encode_kernel_to_renderer(CtrlKernel::AssignSite {
        partition_id: StoragePartitionId::new(1),
        scheme: "https".to_owned(),
        host: "example.test".to_owned(),
        capability_token: 99,
        capabilities: SiteCapabilities {
            frame: nz(FrameEndpointHandle::new(10))?,
            loader: nz(LoaderEndpointHandle::new(11))?,
            storage: nz(StorageEndpointHandle::new(12))?,
            input: nz(InputEndpointHandle::new(13))?,
            a11y: nz(A11yEndpointHandle::new(14))?,
        },
    })?;
    assert_eq!(assign.handles, vec![10, 11, 12, 13, 14]);
    assert_eq!(
        control::decode_kernel_to_renderer(&assign.bytes, &[10, 11, 12, 13, 13]).err(),
        Some(WireError::InvalidDomainValue)
    );

    // 32 live views (> legacy MAX_LIVE_VIEWS = 16).
    for id in 1..=32u64 {
        let cv = control::encode_kernel_to_renderer(CtrlKernel::CreateView {
            view: nz(ViewId::new(id))?,
            width: 1280,
            height: 720,
            scale_milli: 2000,
        })?;
        assert!(control::decode_kernel_to_renderer(&cv.bytes, &cv.handles).is_ok());
    }

    let load = control::encode_kernel_to_renderer(CtrlKernel::LoadDocument {
        view: nz(ViewId::new(32))?,
        nav: NavId::new(1),
        task: nz(TaskId::new(1))?,
        request: nz(RequestId::new(1))?,
        url: "https://example.test/huge".to_owned(),
        html_pipe: nz(DocumentPipeHandle::new(20))?,
        scroll_x: 0,
        scroll_y: 0,
        first_frame: nz(FrameSeq::new(1))?,
        initial_credit: 1024 * 1024,
    })?;
    assert_eq!(load.handles, vec![20]);

    let form = control::encode_renderer_to_kernel(CtrlRenderer::FormSubmit {
        view: nz(ViewId::new(32))?,
        nav: NavId::new(1),
        action: "https://example.test/upload".to_owned(),
        method: 1,
        encoding: 2,
        body_pipe: Some(nz(FormBodyPipeHandle::new(21))?),
        content_length: Some(500 * 1024 * 1024),
    })?;
    assert_eq!(form.handles, vec![21]);

    // 3 batches x 512 matches = 1,536 (> legacy 1,024 cap); 2 batches x 512 stops = 1,024 (> 512).
    let find = control::encode_renderer_to_kernel(CtrlRenderer::FindBatch {
        request: nz(RequestId::new(2))?,
        matches: (0..512u64)
            .map(|i| FindMatch {
                text_handle: i + 1,
                start_utf16: 0,
                end_utf16: 4,
            })
            .collect(),
        done: false,
    })?;
    assert!(control::decode_renderer_to_kernel(&find.bytes, &find.handles).is_ok());

    let focus = control::encode_renderer_to_kernel(CtrlRenderer::FocusBatch {
        request: nz(RequestId::new(3))?,
        stops: (0..512u64)
            .map(|i| ControlFocusStop {
                id: i + 1,
                dom_handle: i + 1,
                label: "input".to_owned(),
            })
            .collect(),
        done: true,
    })?;
    assert!(control::decode_renderer_to_kernel(&focus.bytes, &focus.handles).is_ok());

    let eval_done = control::encode_renderer_to_kernel(CtrlRenderer::EvalDone {
        view: nz(ViewId::new(1))?,
        nav: NavId::new(1),
        task: nz(TaskId::new(1))?,
        request: nz(RequestId::new(4))?,
        dom_mutations: 0,
        painted: false,
        value: String::new(),
        pipe: Some(nz(ResultPipeHandle::new(22))?),
    })?;
    assert_eq!(eval_done.handles, vec![22]);

    let init = control::encode_kernel_to_renderer(CtrlKernel::InitRenderer {
        process_id: ProcessId::new(7),
        protocol_version: control::INTERFACE_VERSION,
    })?;
    assert!(
        control::trace_kernel_to_renderer(&init.bytes, &init.handles)?.contains("InitRenderer")
    );
    Ok(())
}

#[test]
fn dialogs_permissions_and_clipboard_round_trip() -> Result<(), WireError> {
    let view = nz(ViewId::new(1))?;

    // Dialogs: multi-file capability handoff rejects duplicate FileHandle.
    let files_enc = dialogs::encode_host_to_renderer(DlgHost::FilesSelected {
        dialog_id: nz(DialogId::new(1))?,
        files: vec![
            SelectedFile {
                name: "a.txt".to_owned(),
                size_bytes: 12,
                handle: nz(FileHandle::new(50))?,
            },
            SelectedFile {
                name: "b.txt".to_owned(),
                size_bytes: 34,
                handle: nz(FileHandle::new(51))?,
            },
        ],
    })?;
    assert_eq!(files_enc.handles, vec![50, 51]);
    assert_eq!(
        dialogs::decode_host_to_renderer(&files_enc.bytes, &[50, 50]).err(),
        Some(WireError::InvalidDomainValue)
    );

    // Permissions.
    let perm_q = permissions::encode_renderer_to_host(&PermRenderer::Subscribe {
        sub_id: nz(PermSubId::new(1))?,
        name: PermissionName::ClipboardRead,
    })?;
    assert!(
        permissions::trace_renderer_to_host(&perm_q.bytes, &perm_q.handles)?
            .contains("ClipboardRead")
    );
    let perm_s = permissions::encode_host_to_renderer(&PermHost::Status {
        req_id: nz(PermReqId::new(2))?,
        state: PermissionState::Prompt,
    })?;
    assert!(
        permissions::trace_host_to_renderer(&perm_s.bytes, &perm_s.handles)?.contains("Prompt")
    );

    // Clipboard: streaming pipe payload and explicit failure.
    let clip_w = clipboard::encode_renderer_to_host(ClipRenderer::WriteItems {
        req_id: nz(ClipReqId::new(3))?,
        view,
        items: vec![ClipItem {
            mime: "image/png".to_owned(),
            inline_bytes: Vec::new(),
            pipe: Some(nz(PayloadPipeHandle::new(60))?),
        }],
    })?;
    assert_eq!(clip_w.handles, vec![60]);
    let clip_f = clipboard::encode_host_to_renderer(ClipHost::Failed {
        req_id: nz(ClipReqId::new(3))?,
        code: ClipErrorCode::PermissionDenied,
    })?;
    assert!(
        clipboard::trace_host_to_renderer(&clip_f.bytes, &clip_f.handles)?
            .contains("PermissionDenied")
    );
    Ok(())
}

#[test]
fn gpu_devtools_and_extensions_round_trip() -> Result<(), WireError> {
    let view = nz(ViewId::new(1))?;

    // GPU: command ring, shared surface, and timeline fence handles.
    let ctx = gpu::encode_client_to_gpu(ClientToGpu::CreateContext {
        context_id: nz(GpuContextId::new(1))?,
        view,
        api: GpuApi::WebGpu,
        command_ring: nz(CommandRingHandle::new(70))?,
        ring_bytes: 1024 * 1024,
    })?;
    assert_eq!(ctx.handles, vec![70]);
    let surf = gpu::encode_client_to_gpu(ClientToGpu::ImportSurface {
        context_id: nz(GpuContextId::new(1))?,
        resource_id: nz(GpuResourceId::new(2))?,
        surface: nz(SharedSurfaceHandle::new(71))?,
        width: 1920,
        height: 1080,
        format: PixelFormat::Rgba8,
    })?;
    assert_eq!(surf.handles, vec![71]);
    let fence = gpu::encode_client_to_gpu(ClientToGpu::ImportFence {
        context_id: nz(GpuContextId::new(1))?,
        fence_id: nz(GpuResourceId::new(3))?,
        fence: nz(GpuFenceHandle::new(72))?,
    })?;
    assert_eq!(fence.handles, vec![72]);
    let done = gpu::encode_gpu_to_client(&GpuToClient::SubmissionCompleted {
        context_id: nz(GpuContextId::new(1))?,
        seq: nz(SubmissionSeq::new(4))?,
        gpu_time_us: 250,
    })?;
    assert!(gpu::trace_gpu_to_client(&done.bytes, &done.handles)?.contains("SubmissionCompleted"));

    // DevTools: explicit UnsupportedOperation + streaming SessionPipeHandle.
    let dt_attach = dev_tools::encode_broker_to_target(BrokerToTarget::Attach {
        session_id: nz(SessionId::new(1))?,
        view,
        flavor: ProtocolFlavor::BiDi,
        endpoint: Some(nz(AttachEndpointHandle::new(80))?),
    })?;
    assert_eq!(dt_attach.handles, vec![80]);
    let dt_cmd = dev_tools::encode_broker_to_target(BrokerToTarget::SendCommand {
        session_id: nz(SessionId::new(1))?,
        command_id: nz(CommandId::new(9))?,
        method: "HeapProfiler.takeHeapSnapshot".to_owned(),
        params_json: String::new(),
        pipe: Some(nz(SessionPipeHandle::new(81))?),
    })?;
    assert_eq!(dt_cmd.handles, vec![81]);
    let dt_err = dev_tools::encode_target_to_broker(TargetToBroker::CommandError {
        session_id: nz(SessionId::new(1))?,
        command_id: nz(CommandId::new(9))?,
        code: DevToolsErrorCode::UnsupportedOperation,
        message: "not implemented".to_owned(),
    })?;
    assert!(
        dev_tools::trace_target_to_broker(&dt_err.bytes, &dt_err.handles)?
            .contains("UnsupportedOperation")
    );

    // Extensions: scoped endpoint, message port, native port, and blocking webRequest.
    let ext_init = extensions::encode_kernel_to_extension(KernelToExtension::InitExtension {
        extension_id: "ext-1".to_owned(),
        permissions: vec!["webRequest".to_owned(), "webRequestBlocking".to_owned()],
        endpoint: nz(ExtensionEndpointHandle::new(90))?,
    })?;
    assert_eq!(ext_init.handles, vec![90]);
    let ext_port = extensions::encode_kernel_to_extension(KernelToExtension::ConnectPort {
        name: "bg".to_owned(),
        port: nz(MessagePortHandle::new(91))?,
    })?;
    assert_eq!(ext_port.handles, vec![91]);
    let ext_wr = extensions::encode_extension_to_kernel(ExtensionToKernel::WebRequestDecision {
        intercept_id: nz(InterceptId::new(5))?,
        action: InterceptAction::ModifyHeaders,
        redirect_url: String::new(),
        headers: vec![ExtHeader {
            name: "x-test".to_owned(),
            value: "1".to_owned(),
        }],
    })?;
    assert!(
        extensions::trace_extension_to_kernel(&ext_wr.bytes, &ext_wr.handles)?
            .contains("ModifyHeaders")
    );
    let ext_nat = extensions::encode_extension_to_kernel(ExtensionToKernel::ConnectNative {
        req_id: nz(ExtReqId::new(6))?,
        host_name: "host.app".to_owned(),
        native_port: nz(NativePortHandle::new(92))?,
    })?;
    assert_eq!(ext_nat.handles, vec![92]);
    Ok(())
}

#[test]
fn legacy_v5_rejects_inverted_version_ranges_and_excess_damage_rects() -> Result<(), WireError> {
    use ae_ipc_schema::{
        FrameSeq as LegacyFrameSeq, KernelToRenderer, MAX_RING_DAMAGE, NavId as LegacyNavId,
        RendererToKernel, ViewId as LegacyViewId, decode_kernel_message, decode_renderer_message,
        encode_kernel_message, encode_renderer_message,
    };

    // Inverted Hello version range must be rejected on decode.
    let mut hello = encode_kernel_message(&KernelToRenderer::Hello {
        min_version: 4,
        max_version: 5,
    })?;
    assert_eq!(
        decode_kernel_message(&hello)?,
        KernelToRenderer::Hello {
            min_version: 4,
            max_version: 5,
        }
    );
    let len = hello.len();
    hello[len - 4..len - 2].copy_from_slice(&5u16.to_le_bytes());
    hello[len - 2..len].copy_from_slice(&4u16.to_le_bytes());
    assert_eq!(
        decode_kernel_message(&hello),
        Err(WireError::EmptyVersionRange)
    );

    // Inverted Reject version range must be rejected on decode.
    let mut reject = encode_renderer_message(&RendererToKernel::Reject {
        min_version: 4,
        max_version: 5,
    })?;
    assert_eq!(
        decode_renderer_message(&reject)?,
        RendererToKernel::Reject {
            min_version: 4,
            max_version: 5,
        }
    );
    let len = reject.len();
    reject[len - 4..len - 2].copy_from_slice(&5u16.to_le_bytes());
    reject[len - 2..len].copy_from_slice(&4u16.to_le_bytes());
    assert_eq!(
        decode_renderer_message(&reject),
        Err(WireError::EmptyVersionRange)
    );

    // FrameReady damage accepts MAX_RING_DAMAGE (8) rects and rejects 9 on both encode and decode.
    assert_eq!(MAX_RING_DAMAGE, 8);
    let view = nz(LegacyViewId::new(1))?;
    let damage_8 = vec![(0u32, 0u32, 4u32, 4u32); MAX_RING_DAMAGE];
    let frame_ok = RendererToKernel::FrameReady {
        view,
        nav: LegacyNavId::new(1),
        frame: LegacyFrameSeq::FIRST,
        copied: 64,
        damage: damage_8.clone(),
    };
    let mut frame_bytes = encode_renderer_message(&frame_ok)?;
    assert_eq!(decode_renderer_message(&frame_bytes)?, frame_ok);

    let mut damage_9 = damage_8;
    damage_9.push((0, 0, 4, 4));
    assert_eq!(
        encode_renderer_message(&RendererToKernel::FrameReady {
            view,
            nav: LegacyNavId::new(1),
            frame: LegacyFrameSeq::FIRST,
            copied: 64,
            damage: damage_9,
        }),
        Err(WireError::BlobTooLong)
    );

    // Mutate wire damage count from 8 to 9 and append one 16-byte RawRect.
    let count_offset = frame_bytes
        .len()
        .checked_sub(MAX_RING_DAMAGE * 16 + 2)
        .ok_or(WireError::UnexpectedEof)?;
    frame_bytes[count_offset..count_offset + 2].copy_from_slice(
        &u16::try_from(MAX_RING_DAMAGE + 1)
            .map_err(|_| WireError::BlobTooLong)?
            .to_le_bytes(),
    );
    frame_bytes.extend_from_slice(&[0u8; 16]);
    assert_eq!(
        decode_renderer_message(&frame_bytes),
        Err(WireError::BlobTooLong)
    );
    Ok(())
}
