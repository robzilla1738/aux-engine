//! Bare-metal Metal 3/4 backend implemented directly on the arm64 Objective-C ABI.
//!
//! This module intentionally does not use `metal-rs`, CoreFoundation helper crates,
//! or system shader-compiler subprocesses. MSL source is produced by clean-room
//! `ae-shader` and passed directly to `MTLDevice newLibraryWithSource:options:error:`.
//!
//! Spec: Apple Metal Shading Language Specification 3.x; Apple Metal Framework
//! headers (`MTLDevice`, `MTLCommandBuffer`, `MTLComputeCommandEncoder`,
//! `MTLRenderCommandEncoder`, `MTLTexture`).

#![allow(unsafe_code)]

mod ffi;

use std::ffi::{CStr, c_void};
use std::ptr;

use crate::{
    BufferBinding, ComputeDispatch, DrawCommand, Extent3d, GpuError, PixelFormat,
    PrimitiveTopology, RenderEntryPoints, RenderPassDesc, TextureUsage,
};

use self::ffi::{Id, MtlClearColor, MtlOrigin, MtlRegion, MtlSize};

const NS_UTF8_STRING_ENCODING: usize = 4;
const MTL_RESOURCE_STORAGE_MODE_SHARED: usize = 0;
const MTL_PIXEL_FORMAT_RGBA8_UNORM: usize = 70;
const MTL_PIXEL_FORMAT_RGBA8_UNORM_SRGB: usize = 71;
const MTL_PIXEL_FORMAT_BGRA8_UNORM: usize = 80;
const MTL_PIXEL_FORMAT_RGBA16_FLOAT: usize = 115;
const MTL_PIXEL_FORMAT_RGBA32_FLOAT: usize = 125;
const MTL_LOAD_ACTION_CLEAR: usize = 2;
const MTL_STORE_ACTION_STORE: usize = 1;
const MTL_PRIMITIVE_TYPE_TRIANGLE: usize = 3;
const MTL_PRIMITIVE_TYPE_TRIANGLE_STRIP: usize = 4;
const MTL_COMMAND_BUFFER_STATUS_COMPLETED: usize = 4;

#[derive(Debug)]
struct OwnedObject {
    ptr: Id,
}

impl OwnedObject {
    fn adopt(ptr: Id, what: &str) -> Result<Self, GpuError> {
        if ptr.is_null() {
            return Err(GpuError::ResourceCreation(format!(
                "Metal returned null for {what}"
            )));
        }
        Ok(Self { ptr })
    }

    const fn raw(&self) -> Id {
        self.ptr
    }
}

impl Drop for OwnedObject {
    fn drop(&mut self) {
        ffi::release_object(self.ptr);
    }
}

#[derive(Debug)]
struct AutoreleasePool {
    object: Id,
}

impl AutoreleasePool {
    fn new() -> Result<Self, GpuError> {
        let cls = ffi::class(c"NSAutoreleasePool").ok_or_else(|| {
            GpuError::DeviceCreation("Objective-C class NSAutoreleasePool not found".into())
        })?;
        let new_sel = required_selector(c"new")?;
        let object = ffi::send_id0(cls, new_sel);
        if object.is_null() {
            return Err(GpuError::DeviceCreation(
                "failed to allocate NSAutoreleasePool".into(),
            ));
        }
        Ok(Self { object })
    }
}

impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        if let Some(drain) = ffi::selector(c"drain") {
            ffi::send_void0(self.object, drain);
        }
    }
}

fn required_selector(name: &CStr) -> Result<ffi::Sel, GpuError> {
    ffi::selector(name).ok_or_else(|| {
        GpuError::DeviceCreation(format!(
            "Objective-C selector '{}' unavailable",
            name.to_string_lossy()
        ))
    })
}

fn metal_error(prefix: &str, error_object: Id) -> GpuError {
    if error_object.is_null() {
        return GpuError::PipelineCreation(format!(
            "{prefix}: Metal returned null without NSError"
        ));
    }
    let Some(description_sel) = ffi::selector(c"localizedDescription") else {
        return GpuError::PipelineCreation(format!("{prefix}: unknown Metal error"));
    };
    let description = ffi::send_id0(error_object, description_sel);
    if description.is_null() {
        return GpuError::PipelineCreation(format!("{prefix}: unknown Metal error"));
    }
    let Some(utf8_sel) = ffi::selector(c"UTF8String") else {
        return GpuError::PipelineCreation(format!("{prefix}: unknown Metal error"));
    };
    let c_text = ffi::send_cptr0(description, utf8_sel);
    if c_text.is_null() {
        return GpuError::PipelineCreation(format!("{prefix}: unknown Metal error"));
    }
    // SAFETY: `c_text` is documented by Foundation as a NUL-terminated UTF-8
    // string owned by the live NSString. It is copied immediately here and is
    // not used after the surrounding autorelease pool drains.
    #[allow(unsafe_code)]
    let text = unsafe { CStr::from_ptr(c_text) }
        .to_string_lossy()
        .into_owned();
    GpuError::PipelineCreation(format!("{prefix}: {text}"))
}

fn make_nsstring(text: &str) -> Result<OwnedObject, GpuError> {
    if text.bytes().any(|b| b == 0) {
        return Err(GpuError::Validation(
            "Objective-C string input contains NUL".into(),
        ));
    }
    let cls = ffi::class(c"NSString")
        .ok_or_else(|| GpuError::DeviceCreation("Objective-C class NSString not found".into()))?;
    let init = required_selector(c"initWithBytes:length:encoding:")?;
    let alloc = ffi::send_id0(cls, required_selector(c"alloc")?);
    if alloc.is_null() {
        return Err(GpuError::ResourceCreation(
            "NSString alloc returned null".into(),
        ));
    }
    let object = ffi::send_id2_ptr_usize_usize(
        alloc,
        init,
        text.as_ptr().cast::<c_void>(),
        text.len(),
        NS_UTF8_STRING_ENCODING,
    );
    if object.is_null() {
        // In Objective-C memory management, `init*` consumes `self` (`alloc`)
        // and already releases it before returning `nil`; releasing `alloc`
        // again would be a double-release on OOM.
        return Err(GpuError::ResourceCreation(
            "NSString initWithBytes:length:encoding: returned null".into(),
        ));
    }
    Ok(OwnedObject { ptr: object })
}

/// Retained Metal device and command queue.
#[derive(Debug)]
pub(crate) struct MetalDevice {
    device: OwnedObject,
    queue: OwnedObject,
}

/// Retained Metal shader library.
#[derive(Debug)]
pub(crate) struct MetalLibrary {
    object: OwnedObject,
}

/// Retained Metal compute pipeline state.
#[derive(Debug)]
pub(crate) struct MetalComputePipeline {
    object: OwnedObject,
}

/// Retained Metal render pipeline state.
#[derive(Debug)]
pub(crate) struct MetalRenderPipeline {
    object: OwnedObject,
}

/// Retained shared-storage Metal buffer.
#[derive(Debug)]
pub(crate) struct MetalBuffer {
    object: OwnedObject,
    len: usize,
}

/// Retained Metal texture.
#[derive(Debug)]
pub(crate) struct MetalTexture {
    object: OwnedObject,
}

impl MetalDevice {
    pub(crate) fn new() -> Result<Self, GpuError> {
        let _pool = AutoreleasePool::new()?;
        let device_ptr = ffi::create_system_default_device().ok_or_else(|| {
            GpuError::DeviceCreation("MTLCreateSystemDefaultDevice returned null".into())
        })?;
        let device = OwnedObject::adopt(device_ptr, "system default Metal device")?;
        let queue_ptr = ffi::send_id0(device.raw(), required_selector(c"newCommandQueue")?);
        if queue_ptr.is_null() {
            return Err(GpuError::DeviceCreation(
                "MTLDevice newCommandQueue returned null".into(),
            ));
        }
        let queue = OwnedObject::adopt(queue_ptr, "Metal command queue")?;
        Ok(Self { device, queue })
    }

    pub(crate) fn create_library(&self, msl: &str) -> Result<MetalLibrary, GpuError> {
        let _pool = AutoreleasePool::new()?;
        let source = make_nsstring(msl)?;
        let mut error: Id = ptr::null_mut();
        let selector = required_selector(c"newLibraryWithSource:options:error:")?;
        let object = ffi::send_new_library(
            self.device.raw(),
            selector,
            source.raw(),
            ptr::null_mut(),
            &raw mut error,
        );
        if object.is_null() {
            return Err(metal_error(
                "Metal shader library compilation failed",
                error,
            ));
        }
        Ok(MetalLibrary {
            object: OwnedObject::adopt(object, "Metal shader library")?,
        })
    }

    fn new_function(library: &MetalLibrary, entry_point: &str) -> Result<OwnedObject, GpuError> {
        let name = make_nsstring(entry_point)?;
        let selector = required_selector(c"newFunctionWithName:")?;
        let function = ffi::send_id1_id(library.object.raw(), selector, name.raw());
        if function.is_null() {
            return Err(GpuError::PipelineCreation(format!(
                "Metal shader entry point '{entry_point}' not found"
            )));
        }
        OwnedObject::adopt(function, "Metal shader function")
    }

    pub(crate) fn create_compute_pipeline(
        &self,
        library: &MetalLibrary,
        entry_point: &str,
    ) -> Result<MetalComputePipeline, GpuError> {
        let _pool = AutoreleasePool::new()?;
        let function = Self::new_function(library, entry_point)?;
        let mut error: Id = ptr::null_mut();
        let selector = required_selector(c"newComputePipelineStateWithFunction:error:")?;
        let object = ffi::send_new_pipeline_with_error(
            self.device.raw(),
            selector,
            function.raw(),
            &raw mut error,
        );
        if object.is_null() {
            return Err(metal_error("Metal compute pipeline creation failed", error));
        }
        Ok(MetalComputePipeline {
            object: OwnedObject::adopt(object, "Metal compute pipeline")?,
        })
    }

    pub(crate) fn create_render_pipeline(
        &self,
        library: &MetalLibrary,
        entry_points: RenderEntryPoints<'_>,
        color_format: PixelFormat,
    ) -> Result<MetalRenderPipeline, GpuError> {
        let _pool = AutoreleasePool::new()?;
        let vertex = Self::new_function(library, entry_points.vertex)?;
        let fragment = Self::new_function(library, entry_points.fragment)?;

        let cls = ffi::class(c"MTLRenderPipelineDescriptor").ok_or_else(|| {
            GpuError::DeviceCreation(
                "Objective-C class MTLRenderPipelineDescriptor not found".into(),
            )
        })?;
        let init = required_selector(c"init")?;
        let alloc = ffi::send_id0(cls, required_selector(c"alloc")?);
        if alloc.is_null() {
            return Err(GpuError::ResourceCreation(
                "MTLRenderPipelineDescriptor alloc returned null".into(),
            ));
        }
        let descriptor = ffi::send_id0(alloc, init);
        if descriptor.is_null() {
            // In Objective-C memory management, `init` consumes `self` (`alloc`)
            // and already releases it before returning `nil`; do not double-release.
            return Err(GpuError::ResourceCreation(
                "MTLRenderPipelineDescriptor init returned null".into(),
            ));
        }
        let descriptor = OwnedObject::adopt(descriptor, "Metal render pipeline descriptor")?;
        ffi::send_void1_id(
            descriptor.raw(),
            required_selector(c"setVertexFunction:")?,
            vertex.raw(),
        );
        ffi::send_void1_id(
            descriptor.raw(),
            required_selector(c"setFragmentFunction:")?,
            fragment.raw(),
        );
        let attachments = ffi::send_id0(descriptor.raw(), required_selector(c"colorAttachments")?);
        if attachments.is_null() {
            return Err(GpuError::PipelineCreation(
                "MTLRenderPipelineDescriptor colorAttachments returned null".into(),
            ));
        }
        let attachment = ffi::send_id1_usize(
            attachments,
            required_selector(c"objectAtIndexedSubscript:")?,
            0,
        );
        if attachment.is_null() {
            return Err(GpuError::PipelineCreation(
                "Metal render pipeline color attachment 0 returned null".into(),
            ));
        }
        ffi::send_void1_usize(
            attachment,
            required_selector(c"setPixelFormat:")?,
            metal_pixel_format(color_format),
        );
        ffi::send_void1_bool(attachment, required_selector(c"setBlendingEnabled:")?, true);
        ffi::send_void1_usize(
            attachment,
            required_selector(c"setSourceRGBBlendFactor:")?,
            1, // MTLBlendFactorOne: fragment output is premultiplied
        );
        ffi::send_void1_usize(
            attachment,
            required_selector(c"setDestinationRGBBlendFactor:")?,
            5, // MTLBlendFactorOneMinusSourceAlpha
        );
        ffi::send_void1_usize(
            attachment,
            required_selector(c"setSourceAlphaBlendFactor:")?,
            1, // MTLBlendFactorOne
        );
        ffi::send_void1_usize(
            attachment,
            required_selector(c"setDestinationAlphaBlendFactor:")?,
            5, // MTLBlendFactorOneMinusSourceAlpha
        );

        let mut error: Id = ptr::null_mut();
        let selector = required_selector(c"newRenderPipelineStateWithDescriptor:error:")?;
        let object = ffi::send_new_pipeline_with_error(
            self.device.raw(),
            selector,
            descriptor.raw(),
            &raw mut error,
        );
        if object.is_null() {
            return Err(metal_error("Metal render pipeline creation failed", error));
        }
        Ok(MetalRenderPipeline {
            object: OwnedObject::adopt(object, "Metal render pipeline")?,
        })
    }

    pub(crate) fn create_buffer(&self, len: usize) -> Result<MetalBuffer, GpuError> {
        let selector = required_selector(c"newBufferWithLength:options:")?;
        let object = ffi::send_id2_usize_usize(
            self.device.raw(),
            selector,
            len,
            MTL_RESOURCE_STORAGE_MODE_SHARED,
        );
        Ok(MetalBuffer {
            object: OwnedObject::adopt(object, "Metal buffer")?,
            len,
        })
    }

    pub(crate) fn create_buffer_with_data(&self, data: &[u8]) -> Result<MetalBuffer, GpuError> {
        let selector = required_selector(c"newBufferWithBytes:length:options:")?;
        let object = ffi::send_new_buffer_with_bytes(
            self.device.raw(),
            selector,
            data.as_ptr().cast::<c_void>(),
            data.len(),
            MTL_RESOURCE_STORAGE_MODE_SHARED,
        );
        Ok(MetalBuffer {
            object: OwnedObject::adopt(object, "Metal initialized buffer")?,
            len: data.len(),
        })
    }

    pub(crate) fn create_texture(
        &self,
        size: Extent3d,
        format: PixelFormat,
        usage: TextureUsage,
    ) -> Result<MetalTexture, GpuError> {
        let _pool = AutoreleasePool::new()?;
        let cls = ffi::class(c"MTLTextureDescriptor").ok_or_else(|| {
            GpuError::DeviceCreation("Objective-C class MTLTextureDescriptor not found".into())
        })?;
        let descriptor = ffi::send_texture2d_descriptor(
            cls,
            required_selector(c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:")?,
            metal_pixel_format(format),
            size.width as usize,
            size.height as usize,
            false,
        );
        if descriptor.is_null() {
            return Err(GpuError::ResourceCreation(
                "MTLTextureDescriptor texture2DDescriptor returned null".into(),
            ));
        }
        ffi::send_void1_usize(
            descriptor,
            required_selector(c"setUsage:")?,
            metal_texture_usage(usage),
        );
        ffi::send_void1_usize(
            descriptor,
            required_selector(c"setStorageMode:")?,
            MTL_RESOURCE_STORAGE_MODE_SHARED,
        );
        let object = ffi::send_id1_id(
            self.device.raw(),
            required_selector(c"newTextureWithDescriptor:")?,
            descriptor,
        );
        Ok(MetalTexture {
            object: OwnedObject::adopt(object, "Metal texture")?,
        })
    }

    pub(crate) fn execute_compute(
        &self,
        pipeline: &MetalComputePipeline,
        dispatch: ComputeDispatch<'_>,
    ) -> Result<(), GpuError> {
        let _pool = AutoreleasePool::new()?;
        let command_buffer = ffi::send_id0(self.queue.raw(), required_selector(c"commandBuffer")?);
        if command_buffer.is_null() {
            return Err(GpuError::Command(
                "MTLCommandQueue commandBuffer returned null".into(),
            ));
        }
        let encoder = ffi::send_id0(command_buffer, required_selector(c"computeCommandEncoder")?);
        if encoder.is_null() {
            return Err(GpuError::Command(
                "MTLCommandBuffer computeCommandEncoder returned null".into(),
            ));
        }
        ffi::send_void1_id(
            encoder,
            required_selector(c"setComputePipelineState:")?,
            pipeline.object.raw(),
        );
        encode_buffer_bindings(encoder, c"setBuffer:offset:atIndex:", dispatch.bindings)?;
        ffi::send_dispatch(
            encoder,
            required_selector(c"dispatchThreads:threadsPerThreadgroup:")?,
            mtl_size(dispatch.threads),
            mtl_size(dispatch.threads_per_workgroup),
        );
        finish_command_buffer(command_buffer, encoder)
    }

    pub(crate) fn execute_render_pass(
        &self,
        pipeline: &MetalRenderPipeline,
        target: &MetalTexture,
        pass: RenderPassDesc<'_>,
    ) -> Result<(), GpuError> {
        let _pool = AutoreleasePool::new()?;
        let cls = ffi::class(c"MTLRenderPassDescriptor").ok_or_else(|| {
            GpuError::DeviceCreation("Objective-C class MTLRenderPassDescriptor not found".into())
        })?;
        let pass_descriptor = ffi::send_id0(cls, required_selector(c"renderPassDescriptor")?);
        if pass_descriptor.is_null() {
            return Err(GpuError::Command(
                "MTLRenderPassDescriptor renderPassDescriptor returned null".into(),
            ));
        }
        let attachments = ffi::send_id0(pass_descriptor, required_selector(c"colorAttachments")?);
        let attachment = ffi::send_id1_usize(
            attachments,
            required_selector(c"objectAtIndexedSubscript:")?,
            0,
        );
        if attachment.is_null() {
            return Err(GpuError::Command(
                "Metal render pass color attachment 0 returned null".into(),
            ));
        }
        ffi::send_void1_id(
            attachment,
            required_selector(c"setTexture:")?,
            target.object.raw(),
        );
        let load_action = if pass.clear_color.is_some() {
            MTL_LOAD_ACTION_CLEAR
        } else {
            1 // MTLLoadActionLoad
        };
        ffi::send_void1_usize(
            attachment,
            required_selector(c"setLoadAction:")?,
            load_action,
        );
        ffi::send_void1_usize(
            attachment,
            required_selector(c"setStoreAction:")?,
            MTL_STORE_ACTION_STORE,
        );
        if let Some(clear_color) = pass.clear_color {
            ffi::send_void1_clear_color(
                attachment,
                required_selector(c"setClearColor:")?,
                MtlClearColor {
                    red: clear_color[0],
                    green: clear_color[1],
                    blue: clear_color[2],
                    alpha: clear_color[3],
                },
            );
        }

        let command_buffer = ffi::send_id0(self.queue.raw(), required_selector(c"commandBuffer")?);
        if command_buffer.is_null() {
            return Err(GpuError::Command(
                "MTLCommandQueue commandBuffer returned null".into(),
            ));
        }
        let encoder = ffi::send_id1_id(
            command_buffer,
            required_selector(c"renderCommandEncoderWithDescriptor:")?,
            pass_descriptor,
        );
        if encoder.is_null() {
            return Err(GpuError::Command(
                "MTLCommandBuffer renderCommandEncoderWithDescriptor returned null".into(),
            ));
        }
        ffi::send_void1_id(
            encoder,
            required_selector(c"setRenderPipelineState:")?,
            pipeline.object.raw(),
        );
        encode_buffer_bindings(
            encoder,
            c"setVertexBuffer:offset:atIndex:",
            pass.vertex_buffers,
        )?;
        encode_draw(encoder, pass.draw)?;
        finish_command_buffer(command_buffer, encoder)
    }
}

impl MetalBuffer {
    pub(crate) fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), GpuError> {
        if offset
            .checked_add(data.len())
            .is_none_or(|end| end > self.len)
        {
            return Err(GpuError::Validation(
                "Metal buffer write range exceeds allocation".into(),
            ));
        }
        let contents = ffi::send_mut_ptr0(self.object.raw(), required_selector(c"contents")?);
        if contents.is_null() {
            return Err(GpuError::Readback(
                "MTLBuffer contents returned null for write".into(),
            ));
        }
        // SAFETY: `contents` is valid for `self.len` bytes and the checked range
        // ends within the allocation, so adding `offset` stays in bounds.
        #[allow(unsafe_code)]
        let destination = unsafe { contents.cast::<u8>().add(offset) };
        // SAFETY: `destination` is writable for `data.len()` bytes inside the live
        // shared buffer, `data` is readable for the same length, and the regions
        // cannot overlap because `data` is an independent CPU slice.
        #[allow(unsafe_code)]
        unsafe {
            ptr::copy_nonoverlapping(data.as_ptr(), destination, data.len());
        }
        Ok(())
    }

    pub(crate) fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>, GpuError> {
        if offset.checked_add(len).is_none_or(|end| end > self.len) {
            return Err(GpuError::Validation(
                "Metal buffer read range exceeds allocation".into(),
            ));
        }
        let contents = ffi::send_mut_ptr0(self.object.raw(), required_selector(c"contents")?);
        if contents.is_null() {
            return Err(GpuError::Readback(
                "MTLBuffer contents returned null for read".into(),
            ));
        }
        let mut out = vec![0_u8; len];
        // SAFETY: `contents` is valid for `self.len` bytes and the checked range
        // ends within the allocation, so adding `offset` stays in bounds.
        #[allow(unsafe_code)]
        let source = unsafe { contents.cast::<u8>().add(offset) };
        // SAFETY: `source` is readable for `len` bytes inside the live shared
        // buffer, `out` is writable for exactly `len` bytes, and the regions do
        // not overlap because `out` is newly allocated CPU memory.
        #[allow(unsafe_code)]
        unsafe {
            ptr::copy_nonoverlapping(source, out.as_mut_ptr(), len);
        }
        Ok(out)
    }
}

impl MetalTexture {
    pub(crate) fn write(
        &mut self,
        size: Extent3d,
        format: PixelFormat,
        data: &[u8],
    ) -> Result<(), GpuError> {
        let row_bytes = usize::try_from(size.width)
            .ok()
            .and_then(|width| width.checked_mul(format.bytes_per_pixel()))
            .ok_or_else(|| GpuError::Validation("texture row byte size overflows usize".into()))?;
        let byte_len = row_bytes
            .checked_mul(size.height as usize)
            .ok_or_else(|| GpuError::Validation("texture byte size overflows usize".into()))?;
        if data.len() != byte_len {
            return Err(GpuError::Validation(
                "Metal texture upload length does not match texture dimensions".into(),
            ));
        }
        let region = MtlRegion {
            origin: MtlOrigin { x: 0, y: 0, z: 0 },
            size: MtlSize {
                width: size.width as usize,
                height: size.height as usize,
                depth: 1,
            },
        };
        ffi::send_replace_region(
            self.object.raw(),
            required_selector(c"replaceRegion:mipmapLevel:withBytes:bytesPerRow:")?,
            region,
            0,
            data.as_ptr().cast::<c_void>(),
            row_bytes,
        );
        Ok(())
    }

    pub(crate) fn read(&self, size: Extent3d, format: PixelFormat) -> Result<Vec<u8>, GpuError> {
        let row_bytes = usize::try_from(size.width)
            .ok()
            .and_then(|width| width.checked_mul(format.bytes_per_pixel()))
            .ok_or_else(|| GpuError::Validation("texture row byte size overflows usize".into()))?;
        let byte_len = row_bytes
            .checked_mul(size.height as usize)
            .ok_or_else(|| GpuError::Validation("texture byte size overflows usize".into()))?;
        let mut out = vec![0_u8; byte_len];
        let region = MtlRegion {
            origin: MtlOrigin { x: 0, y: 0, z: 0 },
            size: MtlSize {
                width: size.width as usize,
                height: size.height as usize,
                depth: 1,
            },
        };
        ffi::send_get_bytes(
            self.object.raw(),
            required_selector(c"getBytes:bytesPerRow:fromRegion:mipmapLevel:")?,
            out.as_mut_ptr().cast::<c_void>(),
            row_bytes,
            region,
            0,
        );
        Ok(out)
    }
}

fn encode_buffer_bindings(
    encoder: Id,
    selector_name: &CStr,
    bindings: &[BufferBinding<'_>],
) -> Result<(), GpuError> {
    let selector = required_selector(selector_name)?;
    for binding in bindings {
        let crate::BufferInner::Metal(buffer) = &binding.buffer.inner;
        ffi::send_void3_id_usize_usize(
            encoder,
            selector,
            buffer.object.raw(),
            binding.offset,
            binding.index as usize,
        );
    }
    Ok(())
}

fn encode_draw(encoder: Id, draw: DrawCommand) -> Result<(), GpuError> {
    let primitive = match draw.topology {
        PrimitiveTopology::TriangleList => MTL_PRIMITIVE_TYPE_TRIANGLE,
        PrimitiveTopology::TriangleStrip => MTL_PRIMITIVE_TYPE_TRIANGLE_STRIP,
    };
    ffi::send_draw_indexed_like(
        encoder,
        required_selector(c"drawPrimitives:vertexStart:vertexCount:instanceCount:")?,
        primitive,
        draw.first_vertex as usize,
        draw.vertex_count as usize,
        draw.instance_count as usize,
    );
    Ok(())
}

fn finish_command_buffer(command_buffer: Id, encoder: Id) -> Result<(), GpuError> {
    ffi::send_void0(encoder, required_selector(c"endEncoding")?);
    ffi::send_void0(command_buffer, required_selector(c"commit")?);
    ffi::send_void0(command_buffer, required_selector(c"waitUntilCompleted")?);
    let status = ffi::send_usize0(command_buffer, required_selector(c"status")?);
    if status != MTL_COMMAND_BUFFER_STATUS_COMPLETED {
        return Err(GpuError::Command(format!(
            "Metal command buffer completed with error status {status}"
        )));
    }
    Ok(())
}

fn mtl_size(size: Extent3d) -> MtlSize {
    MtlSize {
        width: size.width as usize,
        height: size.height as usize,
        depth: size.depth as usize,
    }
}

const fn metal_pixel_format(format: PixelFormat) -> usize {
    match format {
        PixelFormat::Rgba8Unorm => MTL_PIXEL_FORMAT_RGBA8_UNORM,
        PixelFormat::Rgba8UnormSrgb => MTL_PIXEL_FORMAT_RGBA8_UNORM_SRGB,
        PixelFormat::Bgra8Unorm => MTL_PIXEL_FORMAT_BGRA8_UNORM,
        PixelFormat::Rgba16Float => MTL_PIXEL_FORMAT_RGBA16_FLOAT,
        PixelFormat::Rgba32Float => MTL_PIXEL_FORMAT_RGBA32_FLOAT,
    }
}

const fn metal_texture_usage(usage: TextureUsage) -> usize {
    let mut bits = 0;
    if usage.contains(TextureUsage::SHADER_READ) {
        bits |= 1;
    }
    if usage.contains(TextureUsage::SHADER_WRITE) {
        bits |= 2;
    }
    if usage.contains(TextureUsage::RENDER_TARGET) {
        bits |= 4;
    }
    bits
}
