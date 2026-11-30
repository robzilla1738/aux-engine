#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = ae_ipc_schema::decode_kernel_message(data);
    let _ = ae_ipc_schema::decode_renderer_message(data);
    let structured = ae_testing::ipc_fuzz::mutate_valid_frame_structured(data);
    let _ = ae_ipc_schema::decode_kernel_message(&structured);
    let _ = ae_ipc_schema::decode_renderer_message(&structured);
});
