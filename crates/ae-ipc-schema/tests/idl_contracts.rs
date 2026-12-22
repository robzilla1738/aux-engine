//! Contract, ownership, bounds, float, and handler-dispatch tests for frozen `.aeidl` interfaces.

use ae_ipc_schema::WireError;
use ae_ipc_schema::generated::frame::{
    self, BufferImport, BufferReleaseReason, ChannelHandle, CompositorToProducer,
    CompositorToProducerHandler, FenceHandle, FrameDamage, FrameErrorCode, FrameStats,
    PresentationMode, ProducerToCompositor, ProducerToCompositorHandler, ShmImport,
    ShmRegionHandle, SurfaceDescriptor, SurfaceHandle,
};
use ae_ipc_schema::generated::input::{
    self, CursorKind, EditCommand, EventId, EventTiming, HostToRenderer, HostToRendererHandler,
    InputEvent, KeyAction, KeyEvent, MAX_KEY_TEXT_BYTES, PointerAction, PointerEvent,
    PointerSample, PointerType, RendererToHost,
};
use ae_ipc_schema::generated::loader::{
    self, BodyPipeHandle, CacheMode, ClientToNetwork, ClientToNetworkHandler, CredentialsMode,
    Header, HttpMethod, LoadErrorCode, MAX_HEADERS, MAX_URL_BYTES, NetworkToClient, RedirectMode,
    ReferrerPolicy, RequestDescriptor, RequestDestination, RequestMode, RequestPriority,
    ResponseHead, ResponseType,
};
use ae_ipc_schema::generated::types::{
    DamageRect, FrameSeq, LoadId, NavId, PixelFormat, SurfaceId, ViewId,
};

#[derive(Default)]
struct RecordingInputHost {
    events: usize,
    pings: Vec<u64>,
}

impl HostToRendererHandler for RecordingInputHost {
    type Error = WireError;

    fn on_dispatch(
        &mut self,
        _view: ViewId,
        _nav: NavId,
        _event_id: EventId,
        _event: InputEvent,
    ) -> Result<(), Self::Error> {
        self.events += 1;
        Ok(())
    }

    fn on_set_pointer_capture(
        &mut self,
        _view: ViewId,
        _pointer_id: i32,
        _target_handle: u64,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn on_release_pointer_capture(
        &mut self,
        _view: ViewId,
        _pointer_id: i32,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn on_set_focus(
        &mut self,
        _view: ViewId,
        _nav: NavId,
        _focused: bool,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn on_ping(&mut self, nonce: u64) -> Result<(), Self::Error> {
        self.pings.push(nonce);
        Ok(())
    }
}

#[derive(Default)]
struct RecordingCompositor {
    registered: usize,
    released: usize,
}

impl ProducerToCompositorHandler for RecordingCompositor {
    type Error = WireError;

    fn on_register_surface(
        &mut self,
        _view: ViewId,
        import: BufferImport,
    ) -> Result<(), Self::Error> {
        assert!(import.surface.raw() > 0);
        self.registered += 1;
        Ok(())
    }

    fn on_register_shm(&mut self, _view: ViewId, _import: ShmImport) -> Result<(), Self::Error> {
        Ok(())
    }

    fn on_unregister_surface(
        &mut self,
        _view: ViewId,
        _surface_id: SurfaceId,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn on_commit_frame(
        &mut self,
        _view: ViewId,
        _nav: NavId,
        _frame: FrameSeq,
        _surface_id: SurfaceId,
        _acquire_fence_value: u64,
        _damage: FrameDamage,
        _stats: FrameStats,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn on_attach_child_frame(
        &mut self,
        _parent_view: ViewId,
        _child_view: ViewId,
        _channel: ChannelHandle,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn on_resize(
        &mut self,
        _view: ViewId,
        _width: u32,
        _height: u32,
        _scale_milli: u32,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn on_destroy_view(&mut self, _view: ViewId) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl CompositorToProducerHandler for RecordingCompositor {
    type Error = WireError;

    fn on_surface_registered(
        &mut self,
        _view: ViewId,
        _surface_id: SurfaceId,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn on_frame_presented(
        &mut self,
        _view: ViewId,
        _nav: NavId,
        _frame: FrameSeq,
        _surface_id: SurfaceId,
        _present_time_us: u64,
        _target_interval_us: u64,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn on_release_buffer(
        &mut self,
        _view: ViewId,
        _surface_id: SurfaceId,
        _frame: FrameSeq,
        _release_fence: Option<FenceHandle>,
        _reason: BufferReleaseReason,
    ) -> Result<(), Self::Error> {
        self.released += 1;
        Ok(())
    }

    fn on_begin_frame(
        &mut self,
        _view: ViewId,
        _frame_time_us: u64,
        _deadline_us: u64,
        _target_interval_us: u64,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn on_error(
        &mut self,
        _view: ViewId,
        _code: FrameErrorCode,
        _detail: String,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[derive(Default)]
struct RecordingNetwork {
    starts: usize,
}

impl ClientToNetworkHandler for RecordingNetwork {
    type Error = WireError;

    fn on_start(
        &mut self,
        _load_id: LoadId,
        _request: RequestDescriptor,
        _request_body: Option<BodyPipeHandle>,
        _initial_credit: u64,
    ) -> Result<(), Self::Error> {
        self.starts += 1;
        Ok(())
    }

    fn on_cancel(&mut self, _load_id: LoadId) -> Result<(), Self::Error> {
        Ok(())
    }

    fn on_set_priority(
        &mut self,
        _load_id: LoadId,
        _priority: RequestPriority,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn on_credit(&mut self, _load_id: LoadId, _bytes: u64) -> Result<(), Self::Error> {
        Ok(())
    }

    fn on_pause(&mut self, _load_id: LoadId, _paused: bool) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[test]
fn input_rejects_non_finite_floats_and_oversized_strings() -> Result<(), WireError> {
    let view = ViewId::new(1).ok_or(WireError::InvalidDomainValue)?;
    let event_id = EventId::new(1).ok_or(WireError::InvalidDomainValue)?;

    let nan_msg = HostToRenderer::Dispatch {
        view,
        nav: NavId::new(0),
        event_id,
        event: InputEvent::Pointer(PointerEvent {
            pointer_id: 1,
            pointer_type: PointerType::Mouse,
            action: PointerAction::Move,
            button: -1,
            buttons: 0,
            click_count: 0,
            modifiers: 0,
            is_primary: true,
            sample: PointerSample {
                x: f32::NAN,
                y: 0.0,
                pressure: 0.5,
                tilt_x: 0.0,
                tilt_y: 0.0,
                twist: 0.0,
                timestamp_us: 10,
            },
            coalesced: Vec::new(),
            predicted: Vec::new(),
        }),
    };
    assert_eq!(
        input::encode_host_to_renderer(&nan_msg).err(),
        Some(WireError::InvalidDomainValue)
    );

    let big_key = HostToRenderer::Dispatch {
        view,
        nav: NavId::new(0),
        event_id,
        event: InputEvent::Key(KeyEvent {
            action: KeyAction::Down,
            key: "x".repeat(MAX_KEY_TEXT_BYTES + 1),
            code: "KeyX".to_owned(),
            text: String::new(),
            modifiers: 0,
            repeat: false,
            is_composing: false,
            timestamp_us: 1,
        }),
    };
    assert_eq!(
        input::encode_host_to_renderer(&big_key).err(),
        Some(WireError::StringTooLong)
    );

    let mut host = RecordingInputHost::default();
    let ping = input::encode_host_to_renderer(&HostToRenderer::Ping { nonce: 42 })?;
    input::dispatch_host_to_renderer(&mut host, &ping.bytes, &ping.handles)?;
    assert_eq!(host.pings, vec![42]);

    let edit = input::encode_host_to_renderer(&HostToRenderer::Dispatch {
        view,
        nav: NavId::new(3),
        event_id,
        event: InputEvent::Edit(EditCommand::Undo),
    })?;
    input::dispatch_host_to_renderer(&mut host, &edit.bytes, &edit.handles)?;
    assert_eq!(host.events, 1);

    let ack = input::encode_renderer_to_host(&RendererToHost::Ack {
        view,
        nav: NavId::new(3),
        event_id,
        handled: true,
        default_allowed: false,
        painted: true,
        hover_changed: false,
        timing: EventTiming {
            event_id,
            start_us: 10,
            processing_start_us: 12,
            processing_end_us: 15,
            presentation_us: Some(25),
            interaction_id: 7,
        },
    })?;
    let trace = input::trace_renderer_to_host(&ack.bytes, &ack.handles)?;
    assert!(trace.contains("Input.v1 RendererToHost::Ack"));

    let cursor = input::encode_renderer_to_host(&RendererToHost::SetCursor {
        view,
        cursor: CursorKind::Pointer,
    })?;
    assert!(input::trace_renderer_to_host(&cursor.bytes, &cursor.handles)?.contains("Pointer"));
    Ok(())
}

#[test]
fn frame_rejects_duplicate_and_swapped_owned_handles_and_dispatches() -> Result<(), WireError> {
    let view = ViewId::new(2).ok_or(WireError::InvalidDomainValue)?;
    let surface_id = SurfaceId::new(9).ok_or(WireError::InvalidDomainValue)?;
    let frame_seq = FrameSeq::new(4).ok_or(WireError::InvalidDomainValue)?;
    let descriptor = SurfaceDescriptor {
        surface_id,
        width: 5120,
        height: 2880,
        stride: 5120 * 4,
        format: PixelFormat::Rgba8,
        scale_milli: 2000,
        mode: PresentationMode::SharedSurface,
        color_space_srgb: true,
    };

    // Duplicate handle values must be rejected on encode and decode.
    let dup_msg = ProducerToCompositor::RegisterSurface {
        view,
        import: BufferImport {
            descriptor: descriptor.clone(),
            surface: SurfaceHandle::new(55).ok_or(WireError::InvalidDomainValue)?,
            fence: Some(FenceHandle::new(55).ok_or(WireError::InvalidDomainValue)?),
        },
    };
    assert_eq!(
        frame::encode_producer_to_compositor(dup_msg).err(),
        Some(WireError::InvalidDomainValue)
    );

    let ok_msg = ProducerToCompositor::RegisterSurface {
        view,
        import: BufferImport {
            descriptor,
            surface: SurfaceHandle::new(55).ok_or(WireError::InvalidDomainValue)?,
            fence: Some(FenceHandle::new(56).ok_or(WireError::InvalidDomainValue)?),
        },
    };
    let enc = frame::encode_producer_to_compositor(ok_msg)?;
    assert_eq!(enc.handles, vec![55, 56]);
    assert_eq!(
        frame::decode_producer_to_compositor(&enc.bytes, &[55, 55]).err(),
        Some(WireError::InvalidDomainValue)
    );
    assert_eq!(
        frame::decode_producer_to_compositor(&enc.bytes, &[55]).err(),
        Some(WireError::InvalidDomainValue)
    );
    assert_eq!(
        frame::decode_producer_to_compositor(&enc.bytes, &[0, 56]).err(),
        Some(WireError::InvalidDomainValue)
    );

    let mut comp = RecordingCompositor::default();
    frame::dispatch_producer_to_compositor(&mut comp, &enc.bytes, &enc.handles)?;
    assert_eq!(comp.registered, 1);

    let release = frame::encode_compositor_to_producer(CompositorToProducer::ReleaseBuffer {
        view,
        surface_id,
        frame: frame_seq,
        release_fence: Some(FenceHandle::new(88).ok_or(WireError::InvalidDomainValue)?),
        reason: BufferReleaseReason::Presented,
    })?;
    frame::dispatch_compositor_to_producer(&mut comp, &release.bytes, &release.handles)?;
    assert_eq!(comp.released, 1);

    let shm = frame::encode_producer_to_compositor(ProducerToCompositor::RegisterShm {
        view,
        import: ShmImport {
            descriptor: SurfaceDescriptor {
                surface_id,
                width: 128,
                height: 64,
                stride: 512,
                format: PixelFormat::Bgra8,
                scale_milli: 1000,
                mode: PresentationMode::SharedMemory,
                color_space_srgb: false,
            },
            region: ShmRegionHandle::new(77).ok_or(WireError::InvalidDomainValue)?,
        },
    })?;
    assert!(
        frame::trace_producer_to_compositor(&shm.bytes, &shm.handles)?
            .contains("ShmRegionHandle:77")
    );
    let rect = DamageRect {
        x: 0,
        y: 0,
        width: 10,
        height: 10,
    };
    assert_eq!(rect.width, 10);
    Ok(())
}

#[test]
fn frame_commit_traces_damage_and_stats() -> Result<(), WireError> {
    let view = ViewId::new(2).ok_or(WireError::InvalidDomainValue)?;
    let surface_id = SurfaceId::new(9).ok_or(WireError::InvalidDomainValue)?;
    let frame_seq = FrameSeq::new(4).ok_or(WireError::InvalidDomainValue)?;
    let commit = frame::encode_producer_to_compositor(ProducerToCompositor::CommitFrame {
        view,
        nav: NavId::new(1),
        frame: frame_seq,
        surface_id,
        acquire_fence_value: 1,
        damage: FrameDamage {
            rects: vec![DamageRect {
                x: 0,
                y: 0,
                width: 10,
                height: 10,
            }],
            full_frame: false,
        },
        stats: FrameStats {
            begin_us: 10,
            submit_us: 20,
            paint_us: 5,
            raster_us: 4,
            dom_mutations: 1,
        },
    })?;
    assert!(
        frame::trace_producer_to_compositor(&commit.bytes, &commit.handles)?
            .contains("CommitFrame")
    );
    Ok(())
}

#[test]
fn loader_enforces_bounds_and_dispatches_streaming_pipe() -> Result<(), WireError> {
    let load_id = LoadId::new(10).ok_or(WireError::InvalidDomainValue)?;
    let req = RequestDescriptor {
        url: "https://example.test/data".to_owned(),
        method: HttpMethod::Get,
        headers: vec![Header {
            name: "accept".to_owned(),
            value: "text/html".to_owned(),
        }],
        destination: RequestDestination::Document,
        mode: RequestMode::Navigate,
        credentials: CredentialsMode::Include,
        redirect: RedirectMode::Manual,
        referrer: String::new(),
        referrer_policy: ReferrerPolicy::StrictOriginWhenCrossOrigin,
        integrity: String::new(),
        cache: CacheMode::Default,
        priority: RequestPriority::Highest,
        keepalive: false,
        policy_container: None,
    };
    let start = loader::encode_client_to_network(ClientToNetwork::Start {
        load_id,
        request: req.clone(),
        request_body: Some(BodyPipeHandle::new(33).ok_or(WireError::InvalidDomainValue)?),
        initial_credit: 256 * 1024,
    })?;
    assert_eq!(start.handles, vec![33]);

    let mut net = RecordingNetwork::default();
    loader::dispatch_client_to_network(&mut net, &start.bytes, &start.handles)?;
    assert_eq!(net.starts, 1);

    let mut too_long = req.clone();
    too_long.url = "a".repeat(MAX_URL_BYTES + 1);
    assert_eq!(
        loader::encode_client_to_network(ClientToNetwork::Start {
            load_id,
            request: too_long,
            request_body: None,
            initial_credit: 0,
        })
        .err(),
        Some(WireError::StringTooLong)
    );

    let mut too_many_headers = req;
    too_many_headers.headers = vec![
        Header {
            name: "x".to_owned(),
            value: "y".to_owned(),
        };
        MAX_HEADERS + 1
    ];
    assert_eq!(
        loader::encode_client_to_network(ClientToNetwork::Start {
            load_id,
            request: too_many_headers,
            request_body: None,
            initial_credit: 0,
        })
        .err(),
        Some(WireError::InvalidDomainValue)
    );

    let head = loader::encode_network_to_client(NetworkToClient::Head {
        load_id,
        head: ResponseHead {
            status: 200,
            status_text: "OK".to_owned(),
            response_type: ResponseType::Basic,
            headers: Vec::new(),
            final_url: "https://example.test/data".to_owned(),
            mime_type: "text/html".to_owned(),
            content_length: None,
            from_cache: false,
            cors_exposed: true,
        },
        body_pipe: Some(BodyPipeHandle::new(44).ok_or(WireError::InvalidDomainValue)?),
    })?;
    assert!(
        loader::trace_network_to_client(&head.bytes, &head.handles)?.contains("BodyPipeHandle:44")
    );

    let failed = loader::encode_network_to_client(NetworkToClient::Failed {
        load_id,
        code: LoadErrorCode::BlockedByPolicy,
        detail: "denied".to_owned(),
    })?;
    assert!(
        loader::trace_network_to_client(&failed.bytes, &failed.handles)?
            .contains("BlockedByPolicy")
    );
    Ok(())
}
