//! Clean-room Vulkan 1.3 backend for Linux.
//!
//! This module directly loads `libvulkan.so.1` and implements instance/device,
//! host-visible buffer, SPIR-V module, descriptor, compute pipeline, and compute
//! queue submission logic without `ash`, `wgpu`, or another wrapper crate. The
//! initial compile-time backend intentionally reports explicit unsupported errors
//! for graphics/texture operations rather than faking execution; those remaining
//! operations are documented in the N06 completion report.
//!
//! Spec: Vulkan 1.3 Specification §3 (fundamentals), §4 (initialization),
//! §11 (memory), §13 (compute pipelines), §19 (command buffers).

#![allow(unsafe_code)]
#![allow(non_camel_case_types)]

use std::ffi::{CString, c_char, c_void};
use std::ptr;
use std::rc::Rc;

use crate::{
    BufferUsage, ComputeDispatch, Extent3d, GpuError, PixelFormat, RenderEntryPoints,
    RenderPassDesc, TextureUsage,
};

type VkInstance = *mut c_void;
type VkPhysicalDevice = *mut c_void;
type VkDevice = *mut c_void;
type VkQueue = *mut c_void;
type VkCommandBuffer = *mut c_void;
type VkDeviceMemory = u64;
type VkBuffer = u64;
type VkShaderModule = u64;
type VkPipeline = u64;
type VkPipelineLayout = u64;
type VkDescriptorSetLayout = u64;
type VkDescriptorPool = u64;
type VkDescriptorSet = u64;
type VkCommandPool = u64;
type VkResult = i32;

const VK_SUCCESS: VkResult = 0;
const VK_INCOMPLETE: VkResult = 5;
const VK_STRUCTURE_TYPE_APPLICATION_INFO: u32 = 0;
const VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO: u32 = 1;
const VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO: u32 = 2;
const VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO: u32 = 3;
const VK_STRUCTURE_TYPE_SUBMIT_INFO: u32 = 4;
const VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO: u32 = 5;
const VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE: u32 = 6;
const VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO: u32 = 12;
const VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO: u32 = 16;
const VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO: u32 = 18;
const VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO: u32 = 29;
const VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO: u32 = 30;
const VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO: u32 = 32;
const VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO: u32 = 33;
const VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO: u32 = 34;
const VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET: u32 = 35;
const VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO: u32 = 39;
const VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO: u32 = 40;
const VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO: u32 = 42;
const VK_QUEUE_GRAPHICS_BIT: u32 = 1;
const VK_QUEUE_COMPUTE_BIT: u32 = 2;
const VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT: u32 = 1;
const VK_MEMORY_PROPERTY_HOST_COHERENT_BIT: u32 = 4;
const VK_BUFFER_USAGE_TRANSFER_SRC_BIT: u32 = 1;
const VK_BUFFER_USAGE_TRANSFER_DST_BIT: u32 = 2;
const VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT: u32 = 0x10;
const VK_BUFFER_USAGE_STORAGE_BUFFER_BIT: u32 = 0x20;
const VK_BUFFER_USAGE_VERTEX_BUFFER_BIT: u32 = 0x80;
const VK_DESCRIPTOR_TYPE_STORAGE_BUFFER: u32 = 7;
const VK_SHADER_STAGE_COMPUTE_BIT: u32 = 0x20;
const VK_PIPELINE_BIND_POINT_COMPUTE: u32 = 1;
const VK_COMMAND_POOL_CREATE_TRANSIENT_BIT: u32 = 1;
const VK_COMMAND_BUFFER_LEVEL_PRIMARY: u32 = 0;
const VK_API_VERSION_1_3: u32 = (1 << 22) | (3 << 12);
const VK_WHOLE_SIZE: u64 = u64::MAX;

// SAFETY: POSIX dynamic loader symbols are stable libc/libdl interfaces on Linux.
#[allow(unsafe_code)]
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> i32;
}

macro_rules! vulkan_fn_type {
    ($name:ident, ($($arg:ty),*) -> $ret:ty) => {
        type $name = unsafe extern "C" fn($($arg),*) -> $ret;
    };
}

vulkan_fn_type!(PFN_vkCreateInstance, (*const VkInstanceCreateInfo, *const c_void, *mut VkInstance) -> VkResult);
vulkan_fn_type!(PFN_vkDestroyInstance, (VkInstance, *const c_void) -> ());
vulkan_fn_type!(PFN_vkEnumeratePhysicalDevices, (VkInstance, *mut u32, *mut VkPhysicalDevice) -> VkResult);
vulkan_fn_type!(PFN_vkGetPhysicalDeviceQueueFamilyProperties, (VkPhysicalDevice, *mut u32, *mut VkQueueFamilyProperties) -> ());
vulkan_fn_type!(PFN_vkGetPhysicalDeviceMemoryProperties, (VkPhysicalDevice, *mut VkPhysicalDeviceMemoryProperties) -> ());
vulkan_fn_type!(PFN_vkCreateDevice, (VkPhysicalDevice, *const VkDeviceCreateInfo, *const c_void, *mut VkDevice) -> VkResult);
vulkan_fn_type!(PFN_vkDestroyDevice, (VkDevice, *const c_void) -> ());
vulkan_fn_type!(PFN_vkGetDeviceQueue, (VkDevice, u32, u32, *mut VkQueue) -> ());
vulkan_fn_type!(PFN_vkCreateBuffer, (VkDevice, *const VkBufferCreateInfo, *const c_void, *mut VkBuffer) -> VkResult);
vulkan_fn_type!(PFN_vkDestroyBuffer, (VkDevice, VkBuffer, *const c_void) -> ());
vulkan_fn_type!(PFN_vkGetBufferMemoryRequirements, (VkDevice, VkBuffer, *mut VkMemoryRequirements) -> ());
vulkan_fn_type!(PFN_vkAllocateMemory, (VkDevice, *const VkMemoryAllocateInfo, *const c_void, *mut VkDeviceMemory) -> VkResult);
vulkan_fn_type!(PFN_vkFreeMemory, (VkDevice, VkDeviceMemory, *const c_void) -> ());
vulkan_fn_type!(PFN_vkBindBufferMemory, (VkDevice, VkBuffer, VkDeviceMemory, u64) -> VkResult);
vulkan_fn_type!(PFN_vkMapMemory, (VkDevice, VkDeviceMemory, u64, u64, u32, *mut *mut c_void) -> VkResult);
vulkan_fn_type!(PFN_vkUnmapMemory, (VkDevice, VkDeviceMemory) -> ());
vulkan_fn_type!(PFN_vkFlushMappedMemoryRanges, (VkDevice, u32, *const VkMappedMemoryRange) -> VkResult);
vulkan_fn_type!(PFN_vkInvalidateMappedMemoryRanges, (VkDevice, u32, *const VkMappedMemoryRange) -> VkResult);
vulkan_fn_type!(PFN_vkCreateShaderModule, (VkDevice, *const VkShaderModuleCreateInfo, *const c_void, *mut VkShaderModule) -> VkResult);
vulkan_fn_type!(PFN_vkDestroyShaderModule, (VkDevice, VkShaderModule, *const c_void) -> ());
vulkan_fn_type!(PFN_vkCreateDescriptorSetLayout, (VkDevice, *const VkDescriptorSetLayoutCreateInfo, *const c_void, *mut VkDescriptorSetLayout) -> VkResult);
vulkan_fn_type!(PFN_vkDestroyDescriptorSetLayout, (VkDevice, VkDescriptorSetLayout, *const c_void) -> ());
vulkan_fn_type!(PFN_vkCreatePipelineLayout, (VkDevice, *const VkPipelineLayoutCreateInfo, *const c_void, *mut VkPipelineLayout) -> VkResult);
vulkan_fn_type!(PFN_vkDestroyPipelineLayout, (VkDevice, VkPipelineLayout, *const c_void) -> ());
vulkan_fn_type!(PFN_vkCreateComputePipelines, (VkDevice, u64, u32, *const VkComputePipelineCreateInfo, *const c_void, *mut VkPipeline) -> VkResult);
vulkan_fn_type!(PFN_vkDestroyPipeline, (VkDevice, VkPipeline, *const c_void) -> ());
vulkan_fn_type!(PFN_vkCreateDescriptorPool, (VkDevice, *const VkDescriptorPoolCreateInfo, *const c_void, *mut VkDescriptorPool) -> VkResult);
vulkan_fn_type!(PFN_vkDestroyDescriptorPool, (VkDevice, VkDescriptorPool, *const c_void) -> ());
vulkan_fn_type!(PFN_vkAllocateDescriptorSets, (VkDevice, *const VkDescriptorSetAllocateInfo, *mut VkDescriptorSet) -> VkResult);
vulkan_fn_type!(PFN_vkUpdateDescriptorSets, (VkDevice, u32, *const VkWriteDescriptorSet, u32, *const c_void) -> ());
vulkan_fn_type!(PFN_vkCreateCommandPool, (VkDevice, *const VkCommandPoolCreateInfo, *const c_void, *mut VkCommandPool) -> VkResult);
vulkan_fn_type!(PFN_vkDestroyCommandPool, (VkDevice, VkCommandPool, *const c_void) -> ());
vulkan_fn_type!(PFN_vkAllocateCommandBuffers, (VkDevice, *const VkCommandBufferAllocateInfo, *mut VkCommandBuffer) -> VkResult);
vulkan_fn_type!(PFN_vkFreeCommandBuffers, (VkDevice, VkCommandPool, u32, *const VkCommandBuffer) -> ());
vulkan_fn_type!(PFN_vkBeginCommandBuffer, (VkCommandBuffer, *const VkCommandBufferBeginInfo) -> VkResult);
vulkan_fn_type!(PFN_vkEndCommandBuffer, (VkCommandBuffer) -> VkResult);
vulkan_fn_type!(PFN_vkCmdBindPipeline, (VkCommandBuffer, u32, VkPipeline) -> ());
vulkan_fn_type!(PFN_vkCmdBindDescriptorSets, (VkCommandBuffer, u32, VkPipelineLayout, u32, u32, *const VkDescriptorSet, u32, *const u32) -> ());
vulkan_fn_type!(PFN_vkCmdDispatch, (VkCommandBuffer, u32, u32, u32) -> ());
vulkan_fn_type!(PFN_vkQueueSubmit, (VkQueue, u32, *const VkSubmitInfo, u64) -> VkResult);
vulkan_fn_type!(PFN_vkQueueWaitIdle, (VkQueue) -> VkResult);

#[repr(C)]
#[derive(Debug)]
struct VkApplicationInfo {
    s_type: u32,
    p_next: *const c_void,
    p_application_name: *const c_char,
    application_version: u32,
    p_engine_name: *const c_char,
    engine_version: u32,
    api_version: u32,
}

#[repr(C)]
#[derive(Debug)]
struct VkInstanceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    p_application_info: *const VkApplicationInfo,
    enabled_layer_count: u32,
    pp_enabled_layer_names: *const *const c_char,
    enabled_extension_count: u32,
    pp_enabled_extension_names: *const *const c_char,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct VkExtent3D {
    width: u32,
    height: u32,
    depth: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct VkQueueFamilyProperties {
    queue_flags: u32,
    queue_count: u32,
    timestamp_valid_bits: u32,
    min_image_transfer_granularity: VkExtent3D,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct VkMemoryType {
    property_flags: u32,
    heap_index: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct VkMemoryHeap {
    size: u64,
    flags: u32,
}

#[repr(C)]
#[derive(Debug)]
struct VkPhysicalDeviceMemoryProperties {
    type_count: u32,
    types: [VkMemoryType; 32],
    heap_count: u32,
    heaps: [VkMemoryHeap; 16],
}

#[repr(C)]
#[derive(Debug)]
struct VkDeviceQueueCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    queue_family_index: u32,
    queue_count: u32,
    p_queue_priorities: *const f32,
}

#[repr(C)]
#[derive(Debug)]
struct VkDeviceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    queue_create_info_count: u32,
    p_queue_create_infos: *const VkDeviceQueueCreateInfo,
    enabled_layer_count: u32,
    pp_enabled_layer_names: *const *const c_char,
    enabled_extension_count: u32,
    pp_enabled_extension_names: *const *const c_char,
    p_enabled_features: *const c_void,
}

#[repr(C)]
#[derive(Debug)]
struct VkBufferCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    size: u64,
    usage: u32,
    sharing_mode: u32,
    queue_family_index_count: u32,
    p_queue_family_indices: *const u32,
}

#[repr(C)]
#[derive(Debug)]
struct VkMemoryRequirements {
    size: u64,
    alignment: u64,
    memory_type_bits: u32,
}

#[repr(C)]
#[derive(Debug)]
struct VkMemoryAllocateInfo {
    s_type: u32,
    p_next: *const c_void,
    allocation_size: u64,
    memory_type_index: u32,
}

#[repr(C)]
#[derive(Debug)]
struct VkMappedMemoryRange {
    s_type: u32,
    p_next: *const c_void,
    memory: VkDeviceMemory,
    offset: u64,
    size: u64,
}

#[repr(C)]
#[derive(Debug)]
struct VkShaderModuleCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    code_size: usize,
    p_code: *const u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct VkDescriptorSetLayoutBinding {
    binding: u32,
    descriptor_type: u32,
    descriptor_count: u32,
    stage_flags: u32,
    p_immutable_samplers: *const c_void,
}

#[repr(C)]
#[derive(Debug)]
struct VkDescriptorSetLayoutCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    binding_count: u32,
    p_bindings: *const VkDescriptorSetLayoutBinding,
}

#[repr(C)]
#[derive(Debug)]
struct VkPipelineLayoutCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    set_layout_count: u32,
    p_set_layouts: *const VkDescriptorSetLayout,
    push_constant_range_count: u32,
    p_push_constant_ranges: *const c_void,
}

#[repr(C)]
#[derive(Debug)]
struct VkPipelineShaderStageCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    stage: u32,
    module: VkShaderModule,
    p_name: *const c_char,
    p_specialization_info: *const c_void,
}

#[repr(C)]
#[derive(Debug)]
struct VkComputePipelineCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    stage: VkPipelineShaderStageCreateInfo,
    layout: VkPipelineLayout,
    base_pipeline_handle: VkPipeline,
    base_pipeline_index: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct VkDescriptorPoolSize {
    ty: u32,
    descriptor_count: u32,
}

#[repr(C)]
#[derive(Debug)]
struct VkDescriptorPoolCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    max_sets: u32,
    pool_size_count: u32,
    p_pool_sizes: *const VkDescriptorPoolSize,
}

#[repr(C)]
#[derive(Debug)]
struct VkDescriptorSetAllocateInfo {
    s_type: u32,
    p_next: *const c_void,
    descriptor_pool: VkDescriptorPool,
    descriptor_set_count: u32,
    p_set_layouts: *const VkDescriptorSetLayout,
}

#[repr(C)]
#[derive(Debug)]
struct VkDescriptorBufferInfo {
    buffer: VkBuffer,
    offset: u64,
    range: u64,
}

#[repr(C)]
#[derive(Debug)]
struct VkWriteDescriptorSet {
    s_type: u32,
    p_next: *const c_void,
    dst_set: VkDescriptorSet,
    dst_binding: u32,
    dst_array_element: u32,
    descriptor_count: u32,
    descriptor_type: u32,
    p_image_info: *const c_void,
    p_buffer_info: *const VkDescriptorBufferInfo,
    p_texel_buffer_view: *const c_void,
}

#[repr(C)]
#[derive(Debug)]
struct VkCommandPoolCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    queue_family_index: u32,
}

#[repr(C)]
#[derive(Debug)]
struct VkCommandBufferAllocateInfo {
    s_type: u32,
    p_next: *const c_void,
    command_pool: VkCommandPool,
    level: u32,
    command_buffer_count: u32,
}

#[repr(C)]
#[derive(Debug)]
struct VkCommandBufferBeginInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    p_inheritance_info: *const c_void,
}

#[repr(C)]
#[derive(Debug)]
struct VkSubmitInfo {
    s_type: u32,
    p_next: *const c_void,
    wait_semaphore_count: u32,
    p_wait_semaphores: *const c_void,
    p_wait_dst_stage_mask: *const u32,
    command_buffer_count: u32,
    p_command_buffers: *const VkCommandBuffer,
    signal_semaphore_count: u32,
    p_signal_semaphores: *const c_void,
}

/// Unique `dlopen` handle. Drop closes it, including when a later symbol load fails.
#[derive(Debug)]
struct DlLibrary(*mut c_void);

impl Drop for DlLibrary {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is a live dlopen handle uniquely owned by this guard
            // and is closed exactly once. Vulkan objects that use its symbols are
            // dropped first by shared-owner ordering.
            #[allow(unsafe_code)]
            unsafe {
                let _ = dlclose(self.0);
            }
        }
    }
}

#[derive(Debug)]
struct VulkanApi {
    library: DlLibrary,
    create_instance: PFN_vkCreateInstance,
    destroy_instance: PFN_vkDestroyInstance,
    enumerate_physical_devices: PFN_vkEnumeratePhysicalDevices,
    queue_family_properties: PFN_vkGetPhysicalDeviceQueueFamilyProperties,
    memory_properties: PFN_vkGetPhysicalDeviceMemoryProperties,
    create_device: PFN_vkCreateDevice,
    destroy_device: PFN_vkDestroyDevice,
    get_device_queue: PFN_vkGetDeviceQueue,
    create_buffer: PFN_vkCreateBuffer,
    destroy_buffer: PFN_vkDestroyBuffer,
    buffer_memory_requirements: PFN_vkGetBufferMemoryRequirements,
    allocate_memory: PFN_vkAllocateMemory,
    free_memory: PFN_vkFreeMemory,
    bind_buffer_memory: PFN_vkBindBufferMemory,
    map_memory: PFN_vkMapMemory,
    unmap_memory: PFN_vkUnmapMemory,
    flush_memory: PFN_vkFlushMappedMemoryRanges,
    invalidate_memory: PFN_vkInvalidateMappedMemoryRanges,
    create_shader_module: PFN_vkCreateShaderModule,
    destroy_shader_module: PFN_vkDestroyShaderModule,
    create_descriptor_set_layout: PFN_vkCreateDescriptorSetLayout,
    destroy_descriptor_set_layout: PFN_vkDestroyDescriptorSetLayout,
    create_pipeline_layout: PFN_vkCreatePipelineLayout,
    destroy_pipeline_layout: PFN_vkDestroyPipelineLayout,
    create_compute_pipelines: PFN_vkCreateComputePipelines,
    destroy_pipeline: PFN_vkDestroyPipeline,
    create_descriptor_pool: PFN_vkCreateDescriptorPool,
    destroy_descriptor_pool: PFN_vkDestroyDescriptorPool,
    allocate_descriptor_sets: PFN_vkAllocateDescriptorSets,
    update_descriptor_sets: PFN_vkUpdateDescriptorSets,
    create_command_pool: PFN_vkCreateCommandPool,
    destroy_command_pool: PFN_vkDestroyCommandPool,
    allocate_command_buffers: PFN_vkAllocateCommandBuffers,
    free_command_buffers: PFN_vkFreeCommandBuffers,
    begin_command_buffer: PFN_vkBeginCommandBuffer,
    end_command_buffer: PFN_vkEndCommandBuffer,
    cmd_bind_pipeline: PFN_vkCmdBindPipeline,
    cmd_bind_descriptor_sets: PFN_vkCmdBindDescriptorSets,
    cmd_dispatch: PFN_vkCmdDispatch,
    queue_submit: PFN_vkQueueSubmit,
    queue_wait_idle: PFN_vkQueueWaitIdle,
}

impl Drop for VulkanApi {
    fn drop(&mut self) {
        // Keep the loader mapped until this struct's own teardown finishes.
        // `DlLibrary` closes the handle when the field drops immediately after.
        let _ = self.library.0;
    }
}

fn load_symbol<T>(library: *mut c_void, name: &'static [u8]) -> Result<T, GpuError> {
    // SAFETY: `name` is a static NUL-terminated byte string and `library` is a
    // valid dlopen handle owned by `VulkanApi` while this function runs.
    #[allow(unsafe_code)]
    let ptr = unsafe { dlsym(library, name.as_ptr().cast()) };
    if ptr.is_null() {
        return Err(GpuError::DeviceCreation(format!(
            "Vulkan loader missing symbol {}",
            String::from_utf8_lossy(&name[..name.len().saturating_sub(1)])
        )));
    }
    // SAFETY: Every instantiation in this module names the exact Vulkan core
    // function type exported under that symbol. Function pointers and object
    // pointers have the same representation for the supported Linux ABIs.
    #[allow(unsafe_code)]
    Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&ptr) })
}

impl VulkanApi {
    #[allow(clippy::too_many_lines)]
    fn load() -> Result<Self, GpuError> {
        const RTLD_NOW: i32 = 2;
        // SAFETY: The literal is a valid NUL-terminated soname and dlopen only
        // reads it. `DlLibrary` owns the handle and closes it exactly once.
        #[allow(unsafe_code)]
        let library = DlLibrary(unsafe { dlopen(c"libvulkan.so.1".as_ptr(), RTLD_NOW) });
        if library.0.is_null() {
            return Err(GpuError::BackendUnavailable(
                "libvulkan.so.1 is not installed or not loadable",
            ));
        }
        let raw = library.0;
        Ok(Self {
            library,
            create_instance: load_symbol(raw, b"vkCreateInstance\0")?,
            destroy_instance: load_symbol(raw, b"vkDestroyInstance\0")?,
            enumerate_physical_devices: load_symbol(raw, b"vkEnumeratePhysicalDevices\0")?,
            queue_family_properties: load_symbol(
                raw,
                b"vkGetPhysicalDeviceQueueFamilyProperties\0",
            )?,
            memory_properties: load_symbol(raw, b"vkGetPhysicalDeviceMemoryProperties\0")?,
            create_device: load_symbol(raw, b"vkCreateDevice\0")?,
            destroy_device: load_symbol(raw, b"vkDestroyDevice\0")?,
            get_device_queue: load_symbol(raw, b"vkGetDeviceQueue\0")?,
            create_buffer: load_symbol(raw, b"vkCreateBuffer\0")?,
            destroy_buffer: load_symbol(raw, b"vkDestroyBuffer\0")?,
            buffer_memory_requirements: load_symbol(raw, b"vkGetBufferMemoryRequirements\0")?,
            allocate_memory: load_symbol(raw, b"vkAllocateMemory\0")?,
            free_memory: load_symbol(raw, b"vkFreeMemory\0")?,
            bind_buffer_memory: load_symbol(raw, b"vkBindBufferMemory\0")?,
            map_memory: load_symbol(raw, b"vkMapMemory\0")?,
            unmap_memory: load_symbol(raw, b"vkUnmapMemory\0")?,
            flush_memory: load_symbol(raw, b"vkFlushMappedMemoryRanges\0")?,
            invalidate_memory: load_symbol(raw, b"vkInvalidateMappedMemoryRanges\0")?,
            create_shader_module: load_symbol(raw, b"vkCreateShaderModule\0")?,
            destroy_shader_module: load_symbol(raw, b"vkDestroyShaderModule\0")?,
            create_descriptor_set_layout: load_symbol(raw, b"vkCreateDescriptorSetLayout\0")?,
            destroy_descriptor_set_layout: load_symbol(raw, b"vkDestroyDescriptorSetLayout\0")?,
            create_pipeline_layout: load_symbol(raw, b"vkCreatePipelineLayout\0")?,
            destroy_pipeline_layout: load_symbol(raw, b"vkDestroyPipelineLayout\0")?,
            create_compute_pipelines: load_symbol(raw, b"vkCreateComputePipelines\0")?,
            destroy_pipeline: load_symbol(raw, b"vkDestroyPipeline\0")?,
            create_descriptor_pool: load_symbol(raw, b"vkCreateDescriptorPool\0")?,
            destroy_descriptor_pool: load_symbol(raw, b"vkDestroyDescriptorPool\0")?,
            allocate_descriptor_sets: load_symbol(raw, b"vkAllocateDescriptorSets\0")?,
            update_descriptor_sets: load_symbol(raw, b"vkUpdateDescriptorSets\0")?,
            create_command_pool: load_symbol(raw, b"vkCreateCommandPool\0")?,
            destroy_command_pool: load_symbol(raw, b"vkDestroyCommandPool\0")?,
            allocate_command_buffers: load_symbol(raw, b"vkAllocateCommandBuffers\0")?,
            free_command_buffers: load_symbol(raw, b"vkFreeCommandBuffers\0")?,
            begin_command_buffer: load_symbol(raw, b"vkBeginCommandBuffer\0")?,
            end_command_buffer: load_symbol(raw, b"vkEndCommandBuffer\0")?,
            cmd_bind_pipeline: load_symbol(raw, b"vkCmdBindPipeline\0")?,
            cmd_bind_descriptor_sets: load_symbol(raw, b"vkCmdBindDescriptorSets\0")?,
            cmd_dispatch: load_symbol(raw, b"vkCmdDispatch\0")?,
            queue_submit: load_symbol(raw, b"vkQueueSubmit\0")?,
            queue_wait_idle: load_symbol(raw, b"vkQueueWaitIdle\0")?,
        })
    }
}

fn check_vk(result: VkResult, operation: &str) -> Result<(), GpuError> {
    if result == VK_SUCCESS {
        Ok(())
    } else {
        Err(GpuError::Command(format!(
            "{operation} failed with VkResult {result}"
        )))
    }
}

#[derive(Debug)]
struct SharedDevice {
    api: VulkanApi,
    instance: VkInstance,
    device: VkDevice,
    queue: VkQueue,
    queue_family_index: u32,
    memory_properties: VkPhysicalDeviceMemoryProperties,
}

impl Drop for SharedDevice {
    fn drop(&mut self) {
        if !self.device.is_null() {
            // SAFETY: `device` is a live logical device owned here and all child
            // resources hold `Rc<SharedDevice>`, so they are dropped before this.
            #[allow(unsafe_code)]
            unsafe {
                (self.api.destroy_device)(self.device, ptr::null());
            }
        }
        if !self.instance.is_null() {
            // SAFETY: `instance` is a live Vulkan instance owned here; physical
            // device handles require no destruction.
            #[allow(unsafe_code)]
            unsafe {
                (self.api.destroy_instance)(self.instance, ptr::null());
            }
        }
    }
}

/// Linux Vulkan logical device (`!Send + !Sync`, matching Metal's thread-local
/// ownership model and Vulkan external-synchronization rules).
#[derive(Debug)]
pub(crate) struct VulkanDevice {
    shared: Rc<SharedDevice>,
}

/// Vulkan SPIR-V shader module.
#[derive(Debug)]
pub(crate) struct VulkanShaderModule {
    shared: Rc<SharedDevice>,
    module: VkShaderModule,
}

impl Drop for VulkanShaderModule {
    fn drop(&mut self) {
        // SAFETY: `module` is owned by this object and destroyed on the shared
        // logical device that is kept alive by `shared`.
        #[allow(unsafe_code)]
        unsafe {
            (self.shared.api.destroy_shader_module)(self.shared.device, self.module, ptr::null());
        }
    }
}

/// Vulkan compute pipeline and descriptor layout.
#[derive(Debug)]
pub(crate) struct VulkanComputePipeline {
    shared: Rc<SharedDevice>,
    pipeline: VkPipeline,
    layout: VkPipelineLayout,
    descriptor_layout: VkDescriptorSetLayout,
}

impl Drop for VulkanComputePipeline {
    fn drop(&mut self) {
        // SAFETY: All three handles are uniquely owned here and destroyed in
        // reverse dependency order while `shared` keeps the device alive.
        #[allow(unsafe_code)]
        unsafe {
            (self.shared.api.destroy_pipeline)(self.shared.device, self.pipeline, ptr::null());
        }
        // SAFETY: Same ownership and lifetime proof for the pipeline layout.
        #[allow(unsafe_code)]
        unsafe {
            (self.shared.api.destroy_pipeline_layout)(self.shared.device, self.layout, ptr::null());
        }
        // SAFETY: Same ownership and lifetime proof for the descriptor layout.
        #[allow(unsafe_code)]
        unsafe {
            (self.shared.api.destroy_descriptor_set_layout)(
                self.shared.device,
                self.descriptor_layout,
                ptr::null(),
            );
        }
    }
}

/// Explicitly unavailable placeholder type for the incomplete graphics pipeline
/// portion of this compile-time backend.
#[derive(Debug)]
pub(crate) struct VulkanRenderPipeline;

/// Host-visible Vulkan buffer and backing allocation.
#[derive(Debug)]
pub(crate) struct VulkanBuffer {
    shared: Rc<SharedDevice>,
    buffer: VkBuffer,
    memory: VkDeviceMemory,
    len: usize,
    coherent: bool,
}

impl Drop for VulkanBuffer {
    fn drop(&mut self) {
        // SAFETY: `buffer` is uniquely owned here and no command queues use it
        // because public execution APIs synchronously wait for completion.
        #[allow(unsafe_code)]
        unsafe {
            (self.shared.api.destroy_buffer)(self.shared.device, self.buffer, ptr::null());
        }
        // SAFETY: `memory` is the bound allocation uniquely owned by this buffer.
        #[allow(unsafe_code)]
        unsafe {
            (self.shared.api.free_memory)(self.shared.device, self.memory, ptr::null());
        }
    }
}

/// Explicitly unavailable placeholder type for the incomplete texture/image
/// portion of this compile-time backend.
#[derive(Debug)]
pub(crate) struct VulkanTexture;

impl VulkanDevice {
    /// Initializes a surfaceless Vulkan 1.3 instance, physical device, logical
    /// device, and compute-capable queue.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn new() -> Result<Self, GpuError> {
        let api = VulkanApi::load()?;
        let app = VkApplicationInfo {
            s_type: VK_STRUCTURE_TYPE_APPLICATION_INFO,
            p_next: ptr::null(),
            p_application_name: c"Aux Engine".as_ptr(),
            application_version: 1,
            p_engine_name: c"Aux Engine".as_ptr(),
            engine_version: 1,
            api_version: VK_API_VERSION_1_3,
        };
        let instance_info = VkInstanceCreateInfo {
            s_type: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            p_application_info: &raw const app,
            enabled_layer_count: 0,
            pp_enabled_layer_names: ptr::null(),
            enabled_extension_count: 0,
            pp_enabled_extension_names: ptr::null(),
        };
        let mut instance = ptr::null_mut();
        // SAFETY: All create-info pointers reference live stack objects with the
        // exact Vulkan layouts; `instance` is a valid writable out-handle.
        #[allow(unsafe_code)]
        let result = unsafe {
            (api.create_instance)(&raw const instance_info, ptr::null(), &raw mut instance)
        };
        check_vk(result, "vkCreateInstance")?;
        // Own the instance before any later fallible call. Drop destroys a null
        // device and then this instance, so an early return cannot leak it.
        let mut shared = SharedDevice {
            api,
            instance,
            device: ptr::null_mut(),
            queue: ptr::null_mut(),
            queue_family_index: 0,
            memory_properties: VkPhysicalDeviceMemoryProperties {
                type_count: 0,
                types: [VkMemoryType {
                    property_flags: 0,
                    heap_index: 0,
                }; 32],
                heap_count: 0,
                heaps: [VkMemoryHeap { size: 0, flags: 0 }; 16],
            },
        };

        let mut count = 0_u32;
        // SAFETY: Null output performs the required two-call count query.
        #[allow(unsafe_code)]
        let result = unsafe {
            (shared.api.enumerate_physical_devices)(
                shared.instance,
                &raw mut count,
                ptr::null_mut(),
            )
        };
        if result != VK_SUCCESS && result != VK_INCOMPLETE {
            return Err(GpuError::DeviceCreation(format!(
                "vkEnumeratePhysicalDevices count failed with VkResult {result}"
            )));
        }
        if count == 0 {
            return Err(GpuError::DeviceCreation(
                "no Vulkan physical devices".into(),
            ));
        }
        let mut physical_devices = vec![ptr::null_mut(); count as usize];
        // SAFETY: Vector memory is writable for `count` physical-device handles.
        #[allow(unsafe_code)]
        let result = unsafe {
            (shared.api.enumerate_physical_devices)(
                shared.instance,
                &raw mut count,
                physical_devices.as_mut_ptr(),
            )
        };
        check_vk(result, "vkEnumeratePhysicalDevices")?;

        let mut selected = None;
        for physical in physical_devices {
            let mut family_count = 0_u32;
            // SAFETY: Null output performs the queue-family count query.
            #[allow(unsafe_code)]
            unsafe {
                (shared.api.queue_family_properties)(
                    physical,
                    &raw mut family_count,
                    ptr::null_mut(),
                );
            }
            let mut families = vec![
                VkQueueFamilyProperties {
                    queue_flags: 0,
                    queue_count: 0,
                    timestamp_valid_bits: 0,
                    min_image_transfer_granularity: VkExtent3D {
                        width: 0,
                        height: 0,
                        depth: 0,
                    },
                };
                family_count as usize
            ];
            // SAFETY: `families` is writable for the exact count queried above.
            #[allow(unsafe_code)]
            unsafe {
                (shared.api.queue_family_properties)(
                    physical,
                    &raw mut family_count,
                    families.as_mut_ptr(),
                );
            }
            for (index, family) in families.iter().enumerate() {
                if family.queue_count > 0
                    && (family.queue_flags & VK_QUEUE_COMPUTE_BIT) != 0
                    && (family.queue_flags & VK_QUEUE_GRAPHICS_BIT) != 0
                {
                    selected = u32::try_from(index).ok().map(|index| (physical, index));
                    break;
                }
            }
            if selected.is_some() {
                break;
            }
        }
        let Some((physical, queue_family_index)) = selected else {
            return Err(GpuError::DeviceCreation(
                "no Vulkan queue family supports both graphics and compute".into(),
            ));
        };

        let priority = 1.0_f32;
        let queue_info = VkDeviceQueueCreateInfo {
            s_type: VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            queue_family_index,
            queue_count: 1,
            p_queue_priorities: &raw const priority,
        };
        let device_info = VkDeviceCreateInfo {
            s_type: VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            queue_create_info_count: 1,
            p_queue_create_infos: &raw const queue_info,
            enabled_layer_count: 0,
            pp_enabled_layer_names: ptr::null(),
            enabled_extension_count: 0,
            pp_enabled_extension_names: ptr::null(),
            p_enabled_features: ptr::null(),
        };
        let mut device = ptr::null_mut();
        // SAFETY: Device-create info references live stack objects with exact ABI
        // layout and `device` is a valid writable out-handle.
        #[allow(unsafe_code)]
        let result = unsafe {
            (shared.api.create_device)(
                physical,
                &raw const device_info,
                ptr::null(),
                &raw mut device,
            )
        };
        check_vk(result, "vkCreateDevice")?;
        shared.device = device;
        shared.queue_family_index = queue_family_index;
        let mut queue = ptr::null_mut();
        // SAFETY: Queue zero was explicitly requested from the selected family.
        #[allow(unsafe_code)]
        unsafe {
            (shared.api.get_device_queue)(shared.device, queue_family_index, 0, &raw mut queue);
        }
        shared.queue = queue;
        let memory_properties = shared.api.memory_properties;
        // SAFETY: `memory_properties` is valid writable memory of the exact type.
        #[allow(unsafe_code)]
        unsafe {
            memory_properties(physical, &raw mut shared.memory_properties);
        }
        Ok(Self {
            shared: Rc::new(shared),
        })
    }

    pub(crate) fn create_shader_module(
        &self,
        words: &[u32],
    ) -> Result<VulkanShaderModule, GpuError> {
        if words.len() < 5 || words[0] != ae_shader::SPIRV_MAGIC {
            return Err(GpuError::Validation(
                "Vulkan shader module input is not SPIR-V".into(),
            ));
        }
        let info = VkShaderModuleCreateInfo {
            s_type: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            code_size: std::mem::size_of_val(words),
            p_code: words.as_ptr(),
        };
        let mut module = 0;
        // SAFETY: `words` remains readable for `code_size` bytes throughout this
        // synchronous call and `module` is a valid writable out-handle.
        #[allow(unsafe_code)]
        let result = unsafe {
            (self.shared.api.create_shader_module)(
                self.shared.device,
                &raw const info,
                ptr::null(),
                &raw mut module,
            )
        };
        check_vk(result, "vkCreateShaderModule")?;
        Ok(VulkanShaderModule {
            shared: Rc::clone(&self.shared),
            module,
        })
    }

    pub(crate) fn create_compute_pipeline(
        &self,
        library: &VulkanShaderModule,
        entry_point: &str,
    ) -> Result<VulkanComputePipeline, GpuError> {
        let entry = CString::new(entry_point)
            .map_err(|_| GpuError::Validation("Vulkan compute entry point contains NUL".into()))?;
        let bindings: Vec<VkDescriptorSetLayoutBinding> = (0..32)
            .map(|binding| VkDescriptorSetLayoutBinding {
                binding,
                descriptor_type: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                descriptor_count: 1,
                stage_flags: VK_SHADER_STAGE_COMPUTE_BIT,
                p_immutable_samplers: ptr::null(),
            })
            .collect();
        let layout_info = VkDescriptorSetLayoutCreateInfo {
            s_type: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            binding_count: 32,
            p_bindings: bindings.as_ptr(),
        };
        let mut descriptor_layout = 0;
        // SAFETY: The bindings vector is readable for the declared count and the
        // output handle pointer is valid.
        #[allow(unsafe_code)]
        let result = unsafe {
            (self.shared.api.create_descriptor_set_layout)(
                self.shared.device,
                &raw const layout_info,
                ptr::null(),
                &raw mut descriptor_layout,
            )
        };
        check_vk(result, "vkCreateDescriptorSetLayout")?;
        // Install each live handle before the next fallible create. Drop of a
        // null pipeline or layout is a Vulkan no-op, so a later failure cannot
        // leak the descriptor layout or pipeline layout.
        let mut object = VulkanComputePipeline {
            shared: Rc::clone(&self.shared),
            pipeline: 0,
            layout: 0,
            descriptor_layout,
        };
        let pipeline_layout_info = VkPipelineLayoutCreateInfo {
            s_type: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            set_layout_count: 1,
            p_set_layouts: &raw const object.descriptor_layout,
            push_constant_range_count: 0,
            p_push_constant_ranges: ptr::null(),
        };
        let mut layout = 0;
        // SAFETY: `descriptor_layout` is live and layout info pointers are valid.
        #[allow(unsafe_code)]
        let result = unsafe {
            (self.shared.api.create_pipeline_layout)(
                self.shared.device,
                &raw const pipeline_layout_info,
                ptr::null(),
                &raw mut layout,
            )
        };
        check_vk(result, "vkCreatePipelineLayout")?;
        object.layout = layout;
        let stage = VkPipelineShaderStageCreateInfo {
            s_type: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            stage: VK_SHADER_STAGE_COMPUTE_BIT,
            module: library.module,
            p_name: entry.as_ptr(),
            p_specialization_info: ptr::null(),
        };
        let pipeline_info = VkComputePipelineCreateInfo {
            s_type: VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            stage,
            layout: object.layout,
            base_pipeline_handle: 0,
            base_pipeline_index: -1,
        };
        let mut pipeline = 0;
        // SAFETY: Shader module, layout, entry CString, and create-info pointers
        // are all live for this synchronous pipeline creation call.
        #[allow(unsafe_code)]
        let result = unsafe {
            (self.shared.api.create_compute_pipelines)(
                self.shared.device,
                0,
                1,
                &raw const pipeline_info,
                ptr::null(),
                &raw mut pipeline,
            )
        };
        check_vk(result, "vkCreateComputePipelines")?;
        object.pipeline = pipeline;
        Ok(object)
    }

    pub(crate) fn create_render_pipeline(
        &self,
        _library: &VulkanShaderModule,
        _entry_points: RenderEntryPoints<'_>,
        _color_format: PixelFormat,
    ) -> Result<VulkanRenderPipeline, GpuError> {
        let _ = self;
        Err(GpuError::PipelineCreation(
            "Vulkan graphics pipeline/render-pass backend is not yet implemented in this compile-time milestone".into(),
        ))
    }

    pub(crate) fn create_buffer(
        &self,
        len: usize,
        usage: BufferUsage,
    ) -> Result<VulkanBuffer, GpuError> {
        self.allocate_buffer(len, usage, None)
    }

    pub(crate) fn create_buffer_with_data(
        &self,
        data: &[u8],
        usage: BufferUsage,
    ) -> Result<VulkanBuffer, GpuError> {
        self.allocate_buffer(data.len(), usage, Some(data))
    }

    fn allocate_buffer(
        &self,
        len: usize,
        usage: BufferUsage,
        initial: Option<&[u8]>,
    ) -> Result<VulkanBuffer, GpuError> {
        let info = VkBufferCreateInfo {
            s_type: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            size: len as u64,
            usage: vulkan_buffer_usage(usage),
            sharing_mode: 0,
            queue_family_index_count: 0,
            p_queue_family_indices: ptr::null(),
        };
        let mut buffer = 0;
        // SAFETY: Create-info is a valid exact-layout stack object and `buffer`
        // is a writable out-handle.
        #[allow(unsafe_code)]
        let result = unsafe {
            (self.shared.api.create_buffer)(
                self.shared.device,
                &raw const info,
                ptr::null(),
                &raw mut buffer,
            )
        };
        check_vk(result, "vkCreateBuffer")?;
        // Own the buffer before memory selection, which can fail. `memory == 0`
        // makes `vkFreeMemory` a no-op until a successful allocation is stored.
        let mut object = VulkanBuffer {
            shared: Rc::clone(&self.shared),
            buffer,
            memory: 0,
            len,
            coherent: false,
        };
        let mut requirements = VkMemoryRequirements {
            size: 0,
            alignment: 0,
            memory_type_bits: 0,
        };
        // SAFETY: `buffer` was just created and requirements is valid writable memory.
        #[allow(unsafe_code)]
        unsafe {
            (self.shared.api.buffer_memory_requirements)(
                self.shared.device,
                object.buffer,
                &raw mut requirements,
            );
        }
        let memory_type = choose_memory_type(
            &self.shared.memory_properties,
            requirements.memory_type_bits,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT,
        )?;
        let allocate = VkMemoryAllocateInfo {
            s_type: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            p_next: ptr::null(),
            allocation_size: requirements.size,
            memory_type_index: memory_type,
        };
        let mut memory = 0;
        // SAFETY: Allocate-info is valid and memory is a writable out-handle.
        #[allow(unsafe_code)]
        let result = unsafe {
            (self.shared.api.allocate_memory)(
                self.shared.device,
                &raw const allocate,
                ptr::null(),
                &raw mut memory,
            )
        };
        check_vk(result, "vkAllocateMemory")?;
        object.memory = memory;
        object.coherent = (self.shared.memory_properties.types[memory_type as usize]
            .property_flags
            & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)
            != 0;
        // SAFETY: Buffer and allocation are live compatible handles, offset zero,
        // and the allocation size exactly satisfies the buffer requirements.
        #[allow(unsafe_code)]
        let result = unsafe {
            (self.shared.api.bind_buffer_memory)(
                self.shared.device,
                object.buffer,
                object.memory,
                0,
            )
        };
        check_vk(result, "vkBindBufferMemory")?;
        if let Some(data) = initial {
            object.write(0, data)?;
        }
        Ok(object)
    }

    pub(crate) fn create_texture(
        &self,
        _size: Extent3d,
        _format: PixelFormat,
        _usage: TextureUsage,
    ) -> Result<VulkanTexture, GpuError> {
        let _ = self;
        Err(GpuError::ResourceCreation(
            "Vulkan image/render-target backend is not yet implemented in this compile-time milestone".into(),
        ))
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn execute_compute(
        &self,
        pipeline: &VulkanComputePipeline,
        dispatch: ComputeDispatch<'_>,
    ) -> Result<(), GpuError> {
        let mut descriptor_pool = 0;
        let mut command_pool = 0;
        let mut command_buffer: VkCommandBuffer = ptr::null_mut();
        // `vkQueueWaitIdle` failure can leave the submission pending. Destroying
        // those objects then is a use-after-free. Every earlier failure is idle.
        let mut retain_after_failed_wait = false;
        let outcome = (|| -> Result<(), GpuError> {
            let pool_size = VkDescriptorPoolSize {
                ty: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                descriptor_count: 32,
            };
            let pool_info = VkDescriptorPoolCreateInfo {
                s_type: VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
                p_next: ptr::null(),
                flags: 0,
                max_sets: 1,
                pool_size_count: 1,
                p_pool_sizes: &raw const pool_size,
            };
            let mut created_descriptor_pool = 0;
            // SAFETY: Pool create info points to live stack data and output is valid.
            #[allow(unsafe_code)]
            let result = unsafe {
                (self.shared.api.create_descriptor_pool)(
                    self.shared.device,
                    &raw const pool_info,
                    ptr::null(),
                    &raw mut created_descriptor_pool,
                )
            };
            check_vk(result, "vkCreateDescriptorPool")?;
            descriptor_pool = created_descriptor_pool;
            let allocate_info = VkDescriptorSetAllocateInfo {
                s_type: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                p_next: ptr::null(),
                descriptor_pool,
                descriptor_set_count: 1,
                p_set_layouts: &raw const pipeline.descriptor_layout,
            };
            let mut descriptor_set = 0;
            // SAFETY: Layout and pool are live handles and set output is valid.
            #[allow(unsafe_code)]
            let result = unsafe {
                (self.shared.api.allocate_descriptor_sets)(
                    self.shared.device,
                    &raw const allocate_info,
                    &raw mut descriptor_set,
                )
            };
            check_vk(result, "vkAllocateDescriptorSets")?;

            let mut infos = Vec::with_capacity(dispatch.bindings.len());
            let mut writes = Vec::with_capacity(dispatch.bindings.len());
            for binding in dispatch.bindings {
                let crate::BufferInner::Vulkan(buffer) = &binding.buffer.inner;
                infos.push(VkDescriptorBufferInfo {
                    buffer: buffer.buffer,
                    offset: binding.offset as u64,
                    range: (buffer.len - binding.offset) as u64,
                });
            }
            for (position, binding) in dispatch.bindings.iter().enumerate() {
                writes.push(VkWriteDescriptorSet {
                    s_type: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                    p_next: ptr::null(),
                    dst_set: descriptor_set,
                    dst_binding: binding.index,
                    dst_array_element: 0,
                    descriptor_count: 1,
                    descriptor_type: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                    p_image_info: ptr::null(),
                    p_buffer_info: &raw const infos[position],
                    p_texel_buffer_view: ptr::null(),
                });
            }
            let write_count = u32::try_from(writes.len()).map_err(|_| {
                GpuError::Validation("too many Vulkan descriptor writes for u32".into())
            })?;
            // SAFETY: `writes` and `infos` vectors remain alive for this synchronous
            // descriptor update and each write points at its matching live buffer info.
            #[allow(unsafe_code)]
            unsafe {
                (self.shared.api.update_descriptor_sets)(
                    self.shared.device,
                    write_count,
                    writes.as_ptr(),
                    0,
                    ptr::null(),
                );
            }

            let command_pool_info = VkCommandPoolCreateInfo {
                s_type: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
                p_next: ptr::null(),
                flags: VK_COMMAND_POOL_CREATE_TRANSIENT_BIT,
                queue_family_index: self.shared.queue_family_index,
            };
            let mut created_command_pool = 0;
            // SAFETY: Create-info is valid and output is writable.
            #[allow(unsafe_code)]
            let result = unsafe {
                (self.shared.api.create_command_pool)(
                    self.shared.device,
                    &raw const command_pool_info,
                    ptr::null(),
                    &raw mut created_command_pool,
                )
            };
            check_vk(result, "vkCreateCommandPool")?;
            command_pool = created_command_pool;
            let allocate_command = VkCommandBufferAllocateInfo {
                s_type: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
                p_next: ptr::null(),
                command_pool,
                level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
                command_buffer_count: 1,
            };
            let mut created_command_buffer = ptr::null_mut();
            // SAFETY: Command pool is live and output points to writable handle memory.
            #[allow(unsafe_code)]
            let result = unsafe {
                (self.shared.api.allocate_command_buffers)(
                    self.shared.device,
                    &raw const allocate_command,
                    &raw mut created_command_buffer,
                )
            };
            check_vk(result, "vkAllocateCommandBuffers")?;
            command_buffer = created_command_buffer;
            let begin = VkCommandBufferBeginInfo {
                s_type: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
                p_next: ptr::null(),
                flags: 0,
                p_inheritance_info: ptr::null(),
            };
            // SAFETY: `command_buffer` is a live allocated primary command buffer.
            #[allow(unsafe_code)]
            let result =
                unsafe { (self.shared.api.begin_command_buffer)(command_buffer, &raw const begin) };
            check_vk(result, "vkBeginCommandBuffer")?;
            // SAFETY: The pipeline was created for the compute bind point on this device.
            #[allow(unsafe_code)]
            unsafe {
                (self.shared.api.cmd_bind_pipeline)(
                    command_buffer,
                    VK_PIPELINE_BIND_POINT_COMPUTE,
                    pipeline.pipeline,
                );
            }
            // SAFETY: Descriptor set was allocated from the matching layout and all
            // bound buffers outlive this synchronous submission.
            #[allow(unsafe_code)]
            unsafe {
                (self.shared.api.cmd_bind_descriptor_sets)(
                    command_buffer,
                    VK_PIPELINE_BIND_POINT_COMPUTE,
                    pipeline.layout,
                    0,
                    1,
                    &raw const descriptor_set,
                    0,
                    ptr::null(),
                );
            }
            // SAFETY: Workgroup dimensions were validated non-zero by the safe HAL.
            #[allow(unsafe_code)]
            unsafe {
                (self.shared.api.cmd_dispatch)(
                    command_buffer,
                    dispatch
                        .threads
                        .width
                        .div_ceil(dispatch.threads_per_workgroup.width),
                    dispatch
                        .threads
                        .height
                        .div_ceil(dispatch.threads_per_workgroup.height),
                    dispatch
                        .threads
                        .depth
                        .div_ceil(dispatch.threads_per_workgroup.depth),
                );
            }
            // SAFETY: Command buffer is in the recording state.
            #[allow(unsafe_code)]
            let result = unsafe { (self.shared.api.end_command_buffer)(command_buffer) };
            check_vk(result, "vkEndCommandBuffer")?;
            let submit = VkSubmitInfo {
                s_type: VK_STRUCTURE_TYPE_SUBMIT_INFO,
                p_next: ptr::null(),
                wait_semaphore_count: 0,
                p_wait_semaphores: ptr::null(),
                p_wait_dst_stage_mask: ptr::null(),
                command_buffer_count: 1,
                p_command_buffers: &raw const command_buffer,
                signal_semaphore_count: 0,
                p_signal_semaphores: ptr::null(),
            };
            // SAFETY: Submit info references the live command buffer for this call;
            // `VulkanDevice` is `!Send + !Sync` so queue submission is single-threaded
            // and non-reentrant.
            #[allow(unsafe_code)]
            let result = unsafe {
                (self.shared.api.queue_submit)(self.shared.queue, 1, &raw const submit, 0)
            };
            check_vk(result, "vkQueueSubmit")?;
            // SAFETY: Waiting on the live queue is safe, externally synchronized by
            // `!Send + !Sync` device ownership, and completes before resource destruction.
            #[allow(unsafe_code)]
            let result = unsafe { (self.shared.api.queue_wait_idle)(self.shared.queue) };
            if result != VK_SUCCESS {
                retain_after_failed_wait = true;
                return check_vk(result, "vkQueueWaitIdle");
            }
            Ok(())
        })();
        if !retain_after_failed_wait {
            if !command_buffer.is_null() {
                // SAFETY: The command buffer is not pending: either submission never
                // started or `vkQueueWaitIdle` completed. The pool that allocated it
                // is still alive.
                #[allow(unsafe_code)]
                unsafe {
                    (self.shared.api.free_command_buffers)(
                        self.shared.device,
                        command_pool,
                        1,
                        &raw const command_buffer,
                    );
                }
            }
            // SAFETY: `VK_NULL_HANDLE` command-pool destruction is a no-op. A live
            // pool from this call is uniquely owned and no longer executing.
            #[allow(unsafe_code)]
            unsafe {
                (self.shared.api.destroy_command_pool)(
                    self.shared.device,
                    command_pool,
                    ptr::null(),
                );
            }
            // SAFETY: `VK_NULL_HANDLE` descriptor-pool destruction is a no-op. A live
            // pool from this call is uniquely owned and no longer referenced.
            #[allow(unsafe_code)]
            unsafe {
                (self.shared.api.destroy_descriptor_pool)(
                    self.shared.device,
                    descriptor_pool,
                    ptr::null(),
                );
            }
        }
        outcome
    }

    pub(crate) fn execute_render_pass(
        &self,
        _pipeline: &VulkanRenderPipeline,
        _target: &VulkanTexture,
        _pass: RenderPassDesc<'_>,
    ) -> Result<(), GpuError> {
        let _ = self;
        Err(GpuError::Command(
            "Vulkan render-pass execution is not yet implemented in this compile-time milestone"
                .into(),
        ))
    }
}

impl VulkanBuffer {
    pub(crate) fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), GpuError> {
        let end = offset
            .checked_add(data.len())
            .filter(|&end| end <= self.len)
            .ok_or_else(|| {
                GpuError::Validation("Vulkan buffer write range exceeds allocation".into())
            })?;
        // Spec: Vulkan 1.3 VUID-vkMapMemory-size-00680 requires `size` to be non-zero.
        if data.is_empty() {
            return Ok(());
        }
        let mut mapped = ptr::null_mut();
        // SAFETY: Memory is a live host-visible allocation owned by this buffer,
        // and mapping `[0, VK_WHOLE_SIZE)` guarantees non-zero size and satisfies
        // `nonCoherentAtomSize` alignment for whole-allocation flushes.
        #[allow(unsafe_code)]
        let result = unsafe {
            (self.shared.api.map_memory)(
                self.shared.device,
                self.memory,
                0,
                VK_WHOLE_SIZE,
                0,
                &raw mut mapped,
            )
        };
        check_vk(result, "vkMapMemory")?;
        // SAFETY: `mapped` points to the full live host-visible allocation of at
        // least `self.len` writable bytes; `VulkanBuffer` is `!Sync` and uniquely
        // borrowed via `&mut self`.
        #[allow(unsafe_code)]
        let dst = unsafe { std::slice::from_raw_parts_mut(mapped.cast::<u8>(), self.len) };
        dst[offset..end].copy_from_slice(data);
        let flush_result = if self.coherent {
            Ok(())
        } else {
            let range = VkMappedMemoryRange {
                s_type: VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,
                p_next: ptr::null(),
                memory: self.memory,
                offset: 0,
                size: VK_WHOLE_SIZE,
            };
            // SAFETY: `self.memory` is currently mapped across `[0, VK_WHOLE_SIZE)`,
            // satisfying Vulkan 1.3 §11.2.1 `nonCoherentAtomSize` alignment rules.
            #[allow(unsafe_code)]
            let result =
                unsafe { (self.shared.api.flush_memory)(self.shared.device, 1, &raw const range) };
            check_vk(result, "vkFlushMappedMemoryRanges")
        };
        // SAFETY: Always unmap the live mapping created above, even if flush failed.
        #[allow(unsafe_code)]
        unsafe {
            (self.shared.api.unmap_memory)(self.shared.device, self.memory);
        }
        flush_result
    }

    pub(crate) fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>, GpuError> {
        let end = offset
            .checked_add(len)
            .filter(|&end| end <= self.len)
            .ok_or_else(|| {
                GpuError::Validation("Vulkan buffer read range exceeds allocation".into())
            })?;
        // Spec: Vulkan 1.3 VUID-vkMapMemory-size-00680 requires `size` to be non-zero.
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut mapped = ptr::null_mut();
        // SAFETY: Memory is a live host-visible allocation owned by this buffer,
        // and mapping `[0, VK_WHOLE_SIZE)` guarantees non-zero size and satisfies
        // `nonCoherentAtomSize` alignment for whole-allocation invalidation.
        #[allow(unsafe_code)]
        let result = unsafe {
            (self.shared.api.map_memory)(
                self.shared.device,
                self.memory,
                0,
                VK_WHOLE_SIZE,
                0,
                &raw mut mapped,
            )
        };
        check_vk(result, "vkMapMemory")?;
        // Spec: Vulkan 1.3 VUID-VkMappedMemoryRange-memory-00684 requires memory
        // to be host-mapped BEFORE calling `vkInvalidateMappedMemoryRanges`.
        let invalidate_result = if self.coherent {
            Ok(())
        } else {
            let range = VkMappedMemoryRange {
                s_type: VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,
                p_next: ptr::null(),
                memory: self.memory,
                offset: 0,
                size: VK_WHOLE_SIZE,
            };
            // SAFETY: `self.memory` is currently mapped across `[0, VK_WHOLE_SIZE)`,
            // satisfying Vulkan 1.3 §11.2.1 `nonCoherentAtomSize` alignment rules.
            #[allow(unsafe_code)]
            let result = unsafe {
                (self.shared.api.invalidate_memory)(self.shared.device, 1, &raw const range)
            };
            check_vk(result, "vkInvalidateMappedMemoryRanges")
        };
        let out = if invalidate_result.is_ok() {
            let mut out = vec![0_u8; len];
            // SAFETY: `mapped` points to the full live host-visible allocation of at
            // least `self.len` readable bytes, synchronized by invalidation above.
            #[allow(unsafe_code)]
            let src = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), self.len) };
            out.copy_from_slice(&src[offset..end]);
            out
        } else {
            Vec::new()
        };
        // SAFETY: Always unmap the live mapping created above, even if invalidation failed.
        #[allow(unsafe_code)]
        unsafe {
            (self.shared.api.unmap_memory)(self.shared.device, self.memory);
        }
        invalidate_result.map(|()| out)
    }
}

impl VulkanTexture {
    pub(crate) fn write(
        &mut self,
        _size: Extent3d,
        _format: PixelFormat,
        _data: &[u8],
    ) -> Result<(), GpuError> {
        let _ = self;
        Err(GpuError::Validation(
            "Vulkan texture upload is not yet implemented in this compile-time milestone".into(),
        ))
    }

    pub(crate) fn read(&self, _size: Extent3d, _format: PixelFormat) -> Result<Vec<u8>, GpuError> {
        let _ = self;
        Err(GpuError::Readback(
            "Vulkan texture readback is not yet implemented in this compile-time milestone".into(),
        ))
    }
}

fn choose_memory_type(
    properties: &VkPhysicalDeviceMemoryProperties,
    type_bits: u32,
    required: u32,
) -> Result<u32, GpuError> {
    for index in 0..properties.type_count {
        if (type_bits & (1 << index)) != 0
            && (properties.types[index as usize].property_flags & required) == required
        {
            return Ok(index);
        }
    }
    Err(GpuError::ResourceCreation(
        "no Vulkan memory type satisfies host-visible buffer requirements".into(),
    ))
}

const fn vulkan_buffer_usage(usage: BufferUsage) -> u32 {
    let mut bits = 0;
    if usage.contains(BufferUsage::STORAGE_READ) || usage.contains(BufferUsage::STORAGE_WRITE) {
        bits |= VK_BUFFER_USAGE_STORAGE_BUFFER_BIT;
    }
    if usage.contains(BufferUsage::UNIFORM) {
        bits |= VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT;
    }
    if usage.contains(BufferUsage::VERTEX) {
        bits |= VK_BUFFER_USAGE_VERTEX_BUFFER_BIT;
    }
    if usage.contains(BufferUsage::COPY_DST) {
        bits |= VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    }
    if usage.contains(BufferUsage::COPY_SRC) {
        bits |= VK_BUFFER_USAGE_TRANSFER_SRC_BIT;
    }
    bits
}

#[cfg(test)]
mod tests {
    use super::VulkanApi;

    #[test]
    fn vulkan_loader_failure_is_contained() {
        // Missing sonames fail before an instance exists. A soname that loads
        // and then misses a symbol must drop `DlLibrary` on the `?` path.
        // Either result stays inside `Result` and releases the loader handle.
        let loaded = VulkanApi::load();
        if let Err(err) = loaded {
            let text = err.to_string();
            assert!(
                text.contains("libvulkan") || text.contains("Vulkan") || text.contains("symbol"),
                "{text}"
            );
        }
    }
}
