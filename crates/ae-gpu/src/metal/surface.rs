//! Exportable `IOSurface`-backed Metal textures and `MTLSharedEvent` timeline fences (`HOST-09a`).
//!
//! Contains zero `unsafe` blocks: every CoreFoundation, `IOSurface`, and Metal
//! call routes through audited helpers in `metal::ffi`, and every retained
//! handle releases via RAII `Drop`.
//!
//! Spec: Apple `IOSurface` Framework; Apple Metal `MTLSharedEvent`.

use std::ffi::c_void;

use crate::surface::SharedSurfaceDesc;
use crate::{Extent3d, GpuError, PixelFormat};

use super::ffi::{self, Id, MtlClearColor, MtlOrigin, MtlRegion, MtlSize};
use super::{
    AutoreleasePool, MTL_COMMAND_BUFFER_STATUS_COMPLETED, MTL_LOAD_ACTION_CLEAR,
    MTL_STORE_ACTION_STORE, MetalDevice, OwnedObject, metal_pixel_format, metal_texture_usage,
    required_selector,
};

const IOSURFACE_PIXEL_FORMAT_BGRA: i32 = 0x4247_5241; // 'BGRA'
const IOSURFACE_PIXEL_FORMAT_RGBA: i32 = 0x5247_4241; // 'RGBA'
const IOSURFACE_PIXEL_FORMAT_RG_HALF: i32 = 0x5247_6841; // 'RGhA'

#[derive(Debug)]
struct CfObject {
    ptr: Id,
}

impl CfObject {
    fn adopt(ptr: Id, what: &str) -> Result<Self, GpuError> {
        if ptr.is_null() {
            return Err(GpuError::ResourceCreation(format!(
                "CoreFoundation/IOSurface returned null for {what}"
            )));
        }
        Ok(Self { ptr })
    }

    const fn raw(&self) -> Id {
        self.ptr
    }
}

impl Drop for CfObject {
    fn drop(&mut self) {
        ffi::cf_release(self.ptr);
    }
}

/// Exportable `IOSurface` wrapped as a zero-copy `MTLTexture`.
#[derive(Debug)]
pub(crate) struct MetalSharedSurface {
    texture: OwnedObject,
    iosurface: CfObject,
    id: u32,
    width: u32,
    height: u32,
    bytes_per_row: usize,
    format: PixelFormat,
}

impl MetalSharedSurface {
    pub(crate) fn create(device: &MetalDevice, desc: SharedSurfaceDesc) -> Result<Self, GpuError> {
        let _ = desc.validate()?;
        let width_i32 = i32::try_from(desc.width)
            .map_err(|_| GpuError::Validation("IOSurface width exceeds i32::MAX".into()))?;
        let height_i32 = i32::try_from(desc.height)
            .map_err(|_| GpuError::Validation("IOSurface height exceeds i32::MAX".into()))?;
        let bpe_i32 = i32::try_from(desc.format.bytes_per_pixel())
            .map_err(|_| GpuError::Validation("IOSurface bytes per element overflow".into()))?;
        let fourcc = iosurface_fourcc(desc.format)?;

        let k_width = CfObject::adopt(ffi::cf_string_utf8("IOSurfaceWidth"), "IOSurfaceWidth")?;
        let k_height = CfObject::adopt(ffi::cf_string_utf8("IOSurfaceHeight"), "IOSurfaceHeight")?;
        let k_bpe = CfObject::adopt(
            ffi::cf_string_utf8("IOSurfaceBytesPerElement"),
            "IOSurfaceBytesPerElement",
        )?;
        let k_fmt = CfObject::adopt(
            ffi::cf_string_utf8("IOSurfacePixelFormat"),
            "IOSurfacePixelFormat",
        )?;
        let k_global = CfObject::adopt(
            ffi::cf_string_utf8("IOSurfaceIsGlobal"),
            "IOSurfaceIsGlobal",
        )?;
        let v_width = CfObject::adopt(ffi::cf_number_i32(&width_i32), "width CFNumber")?;
        let v_height = CfObject::adopt(ffi::cf_number_i32(&height_i32), "height CFNumber")?;
        let v_bpe = CfObject::adopt(ffi::cf_number_i32(&bpe_i32), "bpe CFNumber")?;
        let v_fmt = CfObject::adopt(ffi::cf_number_i32(&fourcc), "format CFNumber")?;
        // `kCFBooleanTrue` is an immortal singleton (never wrapped in `CfObject`).
        let v_global = ffi::cf_boolean_true();

        let keys = [
            k_width.raw(),
            k_height.raw(),
            k_bpe.raw(),
            k_fmt.raw(),
            k_global.raw(),
        ];
        let values = [
            v_width.raw(),
            v_height.raw(),
            v_bpe.raw(),
            v_fmt.raw(),
            v_global,
        ];
        let dict = CfObject::adopt(ffi::cf_dict_create(&keys, &values), "IOSurface dict")?;
        let iosurface = CfObject::adopt(ffi::iosurface_create(dict.raw()), "IOSurfaceCreate")?;
        Self::wrap_iosurface(device, iosurface, desc)
    }

    pub(crate) fn lookup(
        device: &MetalDevice,
        id: u32,
        desc: SharedSurfaceDesc,
    ) -> Result<Self, GpuError> {
        if id == 0 {
            return Err(GpuError::Validation("IOSurfaceID must be non-zero".into()));
        }
        let _ = desc.validate()?;
        let iosurface = CfObject::adopt(ffi::iosurface_lookup(id), "IOSurfaceLookup")?;
        let actual_w = ffi::iosurface_get_width(iosurface.raw());
        let actual_h = ffi::iosurface_get_height(iosurface.raw());
        let want_w = usize::try_from(desc.width).unwrap_or(0);
        let want_h = usize::try_from(desc.height).unwrap_or(0);
        if actual_w != want_w || actual_h != want_h {
            return Err(GpuError::Validation(format!(
                "IOSurface {id} dimensions {actual_w}x{actual_h} != expected {want_w}x{want_h}"
            )));
        }
        Self::wrap_iosurface(device, iosurface, desc)
    }

    fn wrap_iosurface(
        device: &MetalDevice,
        iosurface: CfObject,
        desc: SharedSurfaceDesc,
    ) -> Result<Self, GpuError> {
        let _pool = AutoreleasePool::new()?;
        let id = ffi::iosurface_get_id(iosurface.raw());
        if id == 0 {
            return Err(GpuError::ResourceCreation(
                "IOSurfaceGetID returned 0".into(),
            ));
        }
        let bytes_per_row = ffi::iosurface_get_bytes_per_row(iosurface.raw());
        let tex_desc_cls = ffi::class(c"MTLTextureDescriptor").ok_or_else(|| {
            GpuError::DeviceCreation("Objective-C class MTLTextureDescriptor not found".into())
        })?;
        let tex_desc = ffi::send_texture2d_descriptor(
            tex_desc_cls,
            required_selector(c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:")?,
            metal_pixel_format(desc.format),
            usize::try_from(desc.width).unwrap_or(0),
            usize::try_from(desc.height).unwrap_or(0),
            false,
        );
        if tex_desc.is_null() {
            return Err(GpuError::ResourceCreation(
                "MTLTextureDescriptor returned null".into(),
            ));
        }
        ffi::send_void1_usize(
            tex_desc,
            required_selector(c"setUsage:")?,
            metal_texture_usage(desc.usage),
        );
        let tex_ptr = ffi::send_new_texture_with_iosurface(
            device.device.raw(),
            required_selector(c"newTextureWithDescriptor:iosurface:plane:")?,
            tex_desc,
            iosurface.raw(),
            0,
        );
        let texture = OwnedObject::adopt(tex_ptr, "IOSurface-backed MTLTexture")?;
        Ok(Self {
            texture,
            iosurface,
            id,
            width: desc.width,
            height: desc.height,
            bytes_per_row,
            format: desc.format,
        })
    }

    pub(crate) const fn id(&self) -> u32 {
        self.id
    }

    pub(crate) const fn width(&self) -> u32 {
        self.width
    }

    pub(crate) const fn height(&self) -> u32 {
        self.height
    }

    pub(crate) const fn bytes_per_row(&self) -> usize {
        self.bytes_per_row
    }

    pub(crate) const fn format(&self) -> PixelFormat {
        self.format
    }

    pub(crate) fn read_pixels(&self) -> Result<Vec<u8>, GpuError> {
        let size = Extent3d::new(self.width, self.height, 1);
        let row_bytes = usize::try_from(size.width)
            .ok()
            .and_then(|w| w.checked_mul(self.format.bytes_per_pixel()))
            .ok_or_else(|| GpuError::Validation("readback row size overflow".into()))?;
        let total = row_bytes
            .checked_mul(usize::try_from(size.height).unwrap_or(0))
            .ok_or_else(|| GpuError::Validation("readback buffer size overflow".into()))?;
        let mut out = vec![0_u8; total];
        let region = MtlRegion {
            origin: MtlOrigin { x: 0, y: 0, z: 0 },
            size: MtlSize {
                width: usize::try_from(size.width).unwrap_or(0),
                height: usize::try_from(size.height).unwrap_or(0),
                depth: 1,
            },
        };
        ffi::send_get_bytes(
            self.texture.raw(),
            required_selector(c"getBytes:bytesPerRow:fromRegion:mipmapLevel:")?,
            out.as_mut_ptr().cast::<c_void>(),
            row_bytes,
            region,
            0,
        );
        let _ = self.iosurface.raw();
        Ok(out)
    }
}

/// Hardware GPU timeline fence backed by `MTLSharedEvent`.
#[derive(Debug)]
pub(crate) struct MetalSharedEvent {
    object: OwnedObject,
}

impl MetalSharedEvent {
    pub(crate) fn new(device: &MetalDevice) -> Result<Self, GpuError> {
        let _pool = AutoreleasePool::new()?;
        let ptr = ffi::send_id0(device.device.raw(), required_selector(c"newSharedEvent")?);
        let object = OwnedObject::adopt(ptr, "MTLSharedEvent")?;
        Ok(Self { object })
    }

    pub(crate) fn signaled_value(&self) -> Result<u64, GpuError> {
        Ok(ffi::send_u64_0(
            self.object.raw(),
            required_selector(c"signaledValue")?,
        ))
    }

    pub(crate) fn set_signaled_value(&self, value: u64) -> Result<(), GpuError> {
        ffi::send_void1_u64(
            self.object.raw(),
            required_selector(c"setSignaledValue:")?,
            value,
        );
        Ok(())
    }

    pub(crate) const fn raw(&self) -> Id {
        self.object.raw()
    }
}

impl MetalDevice {
    /// Clears an `IOSurface`-backed texture on the GPU and signals `event` to
    /// `signal_value` with zero CPU pixel copy.
    pub(crate) fn clear_shared_surface_and_signal(
        &self,
        surface: &MetalSharedSurface,
        clear_rgba: [f64; 4],
        event: &MetalSharedEvent,
        wait_value: Option<u64>,
        signal_value: u64,
        wait_completed: bool,
    ) -> Result<(), GpuError> {
        let _pool = AutoreleasePool::new()?;
        let cmd_buf = ffi::send_id0(self.queue.raw(), required_selector(c"commandBuffer")?);
        if cmd_buf.is_null() {
            return Err(GpuError::Command("commandBuffer returned null".into()));
        }
        if let Some(wait) = wait_value {
            ffi::send_void2_id_u64(
                cmd_buf,
                required_selector(c"encodeWaitForEvent:value:")?,
                event.raw(),
                wait,
            );
        }
        let pass_cls = ffi::class(c"MTLRenderPassDescriptor").ok_or_else(|| {
            GpuError::DeviceCreation("Objective-C class MTLRenderPassDescriptor not found".into())
        })?;
        let pass = ffi::send_id0(pass_cls, required_selector(c"renderPassDescriptor")?);
        if pass.is_null() {
            return Err(GpuError::Command(
                "renderPassDescriptor returned null".into(),
            ));
        }
        let attachments = ffi::send_id0(pass, required_selector(c"colorAttachments")?);
        let color0 = ffi::send_id1_usize(
            attachments,
            required_selector(c"objectAtIndexedSubscript:")?,
            0,
        );
        if color0.is_null() {
            return Err(GpuError::Command("colorAttachment[0] returned null".into()));
        }
        ffi::send_void1_id(
            color0,
            required_selector(c"setTexture:")?,
            surface.texture.raw(),
        );
        ffi::send_void1_usize(
            color0,
            required_selector(c"setLoadAction:")?,
            MTL_LOAD_ACTION_CLEAR,
        );
        ffi::send_void1_usize(
            color0,
            required_selector(c"setStoreAction:")?,
            MTL_STORE_ACTION_STORE,
        );
        ffi::send_void1_clear_color(
            color0,
            required_selector(c"setClearColor:")?,
            MtlClearColor {
                red: clear_rgba[0],
                green: clear_rgba[1],
                blue: clear_rgba[2],
                alpha: clear_rgba[3],
            },
        );
        let encoder = ffi::send_id1_id(
            cmd_buf,
            required_selector(c"renderCommandEncoderWithDescriptor:")?,
            pass,
        );
        if encoder.is_null() {
            return Err(GpuError::Command(
                "renderCommandEncoderWithDescriptor: returned null".into(),
            ));
        }
        ffi::send_void0(encoder, required_selector(c"endEncoding")?);
        ffi::send_void2_id_u64(
            cmd_buf,
            required_selector(c"encodeSignalEvent:value:")?,
            event.raw(),
            signal_value,
        );
        ffi::send_void0(cmd_buf, required_selector(c"commit")?);
        if wait_completed {
            ffi::send_void0(cmd_buf, required_selector(c"waitUntilCompleted")?);
            let status = ffi::send_usize0(cmd_buf, required_selector(c"status")?);
            if status != MTL_COMMAND_BUFFER_STATUS_COMPLETED {
                return Err(GpuError::Command(format!(
                    "Metal shared-surface command buffer finished with status {status}"
                )));
            }
        }
        Ok(())
    }
}

fn iosurface_fourcc(format: PixelFormat) -> Result<i32, GpuError> {
    match format {
        PixelFormat::Bgra8Unorm => Ok(IOSURFACE_PIXEL_FORMAT_BGRA),
        PixelFormat::Rgba8Unorm | PixelFormat::Rgba8UnormSrgb => Ok(IOSURFACE_PIXEL_FORMAT_RGBA),
        PixelFormat::Rgba16Float => Ok(IOSURFACE_PIXEL_FORMAT_RG_HALF),
        PixelFormat::Rgba32Float => Err(GpuError::Validation(
            "IOSurface does not define an RGBA32Float fourcc".into(),
        )),
    }
}
