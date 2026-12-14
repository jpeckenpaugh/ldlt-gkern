#![no_std]

use core::panic::PanicInfo;

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop {}
}

static MANIFEST: &[u8] = br#"{"protocol_version":"gkh-adapter/1.0","adapter":{"id":"instance-counter","language":"rust","transport":"wasm-core"},"verbs":{"git_status":{"summary":"instance counter fixture","keywords":["git"],"input_schema":{"type":"object","properties":{"path":{"type":"string","minLength":1,"default":"."}},"required":[],"additionalProperties":false},"output_schema":{"type":"object"},"required_permissions":{"exec":[],"fs_read":[],"fs_write":[],"network":[]}}},"requested_permissions":{"exec":[],"fs_read":[],"fs_write":[],"network":[]},"limits":{"max_output_bytes":1048576}}"#;
static INIT: &[u8] =
    br#"{"ok":true,"protocol_version":"gkh-adapter/1.0","adapter_id":"instance-counter"}"#;
static OK: &[u8] = br#"{"ok":true,"payload":{"available":true,"path":".","status":"first-call"}}"#;
static SECOND: &[u8] =
    br#"{"ok":false,"error":{"code":"ADAPTER_ERROR","message":"second call on same instance"}}"#;

static mut HEAP: [u8; 65536] = [0; 65536];
static mut OFFSET: usize = 0;
static mut CALLS: u32 = 0;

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
        let base = core::ptr::addr_of_mut!(HEAP) as *mut u8 as u32;
        if end > 65536 {
            return 0;
        }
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
        let p = core::ptr::addr_of_mut!(CALLS);
        let n = core::ptr::read_volatile(p);
        core::ptr::write_volatile(p, n.wrapping_add(1));
        if n == 0 {
            pack(OK.as_ptr() as u32, OK.len() as u32)
        } else {
            pack(SECOND.as_ptr() as u32, SECOND.len() as u32)
        }
    }
}
