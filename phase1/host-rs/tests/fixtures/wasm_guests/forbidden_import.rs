#![no_std]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
#[link(wasm_import_module = "wasi_snapshot_preview1")]
extern "C" {
    fn fd_write(fd: u32, iovs: u32, iovs_len: u32, nwritten: u32) -> u32;
}
#[no_mangle]
pub extern "C" fn alloc(_len: u32) -> u32 { 0 }
#[no_mangle]
pub extern "C" fn dealloc(_ptr: u32, _len: u32) {}
#[no_mangle]
pub extern "C" fn gkh_manifest() -> u64 { 0 }
#[no_mangle]
pub extern "C" fn gkh_init(_ptr: u32, _len: u32) -> u64 { 0 }
#[no_mangle]
pub extern "C" fn gkh_call(_ptr: u32, _len: u32) -> u64 {
    unsafe { fd_write(1, 0, 0, 0); }
    0
}
