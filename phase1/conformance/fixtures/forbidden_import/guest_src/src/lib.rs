#![no_std]

use core::panic::PanicInfo;

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop {}
}

#[link(wasm_import_module = "wasi_snapshot_preview1")]
extern "C" {
    fn fd_write(fd: i32, iovs: i32, iovs_len: i32, nwritten: i32) -> i32;
}

static MANIFEST: &[u8] = br#"{"protocol_version":"gkh-adapter/1.0","adapter":{"id":"forbidden-import","language":"rust","transport":"wasm-core"},"verbs":{"git_status":{"summary":"forbidden import fixture","keywords":["git"],"input_schema":{"type":"object","properties":{"path":{"type":"string","minLength":1,"default":"."}},"required":[],"additionalProperties":false},"output_schema":{"type":"object"},"required_permissions":{"exec":[],"fs_read":[],"fs_write":[],"network":[]}}},"requested_permissions":{"exec":[],"fs_read":[],"fs_write":[],"network":[]},"limits":{"max_output_bytes":1048576}}"#;
static INIT: &[u8] =
    br#"{"ok":true,"protocol_version":"gkh-adapter/1.0","adapter_id":"forbidden-import"}"#;
static CALL: &[u8] = br#"{"ok":true,"payload":{"available":true,"path":".","status":""}}"#;

static mut HEAP: [u8; 65536] = [0; 65536];
static mut OFFSET: usize = 0;

fn pack(ptr: u32, len: u32) -> u64 {
    ((ptr as u64) << 32) | (len as u64)
}

#[no_mangle]
pub extern "C" fn alloc(len: u32) -> u32 {
    unsafe {
        let mut off = OFFSET;
        off = (off + 7) & !7;
        let end = match off.checked_add(len as usize) {
            Some(v) => v,
            None => return 0,
        };
        if end > HEAP.len() {
            return 0;
        }
        let base = core::ptr::addr_of_mut!(HEAP) as *mut u8 as u32;
        OFFSET = end;
        base.wrapping_add(off as u32)
    }
}

#[no_mangle]
pub extern "C" fn dealloc(_ptr: u32, _len: u32) {}

#[no_mangle]
pub extern "C" fn gkh_manifest() -> u64 {
    pack(MANIFEST.as_ptr() as u32, MANIFEST.len() as u32)
}

#[no_mangle]
pub extern "C" fn gkh_init(_ptr: u32, _len: u32) -> u64 {
    pack(INIT.as_ptr() as u32, INIT.len() as u32)
}

#[no_mangle]
pub extern "C" fn gkh_call(_ptr: u32, _len: u32) -> u64 {
    unsafe {
        let _ = fd_write(1, 0, 0, 0);
    }
    pack(CALL.as_ptr() as u32, CALL.len() as u32)
}
