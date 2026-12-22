//! Manual probe for the shared-memory ring passing its descriptor over a Unix
//! socket via `SCM_RIGHTS`.
#![allow(clippy::print_stdout, clippy::unwrap_used, clippy::expect_used)]

fn main() {
    let ring = ae_ipc::shm::Ring::create("ae-xproc", 64).expect("create");
    let (mut sender, mut receiver) = ae_ipc::channel_pair().expect("channel_pair");
    let view = ae_ipc_schema::ViewId::new(1).expect("view");
    sender
        .send_with_fd(
            &ae_ipc_schema::KernelToRenderer::AttachRing {
                view,
                name: ring.name().to_owned(),
                bytes: 64,
            },
            ring.raw_fd(),
        )
        .expect("send_with_fd");
    let _ = receiver.recv().expect("recv");
    let fd = receiver.take_fd().expect("inherited fd");
    let adopted = ae_ipc::shm::Ring::from_fd(fd, 64).expect("from_fd");
    adopted.check_magic().expect("magic");
    println!("fd-passing ring probe ok {}", adopted.len());
}
