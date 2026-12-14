#![no_std]
#![allow(static_mut_refs)]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
include!("manifest_rust.inc");

#[link(wasm_import_module = "gkh")]
extern "C" {
    fn gkh_host_exec(ptr: u32, len: u32) -> u32;
    fn gkh_host_handle_len(handle: u32) -> u32;
    fn gkh_host_handle_read(handle: u32, ptr: u32, len: u32) -> u32;
    fn gkh_host_handle_drop(handle: u32);
}

static mut HEAP: [u8; 65536] = [0u8; 65536];
static mut HEAP_OFF: u32 = 0;
const CALL_OK: &str = r#"{"ok":true,"payload":{"available":true,"path":"/x","status":"hello"}}"#;
const CALL_ERR: &str = r#"{"ok":false,"error":{"code":"UNAVAILABLE","message":"host exec returned 0"}}"#;

#[no_mangle]
pub extern "C" fn alloc(len: u32) -> u32 {
    unsafe {
        let base = core::ptr::addr_of_mut!(HEAP) as *mut u8 as u32;
        let aligned = (HEAP_OFF + 7) & !7;
        match aligned.checked_add(len) {
            Some(end) if end <= 65536 => {
                HEAP_OFF = end;
                base + aligned
            }
            _ => 0,
        }
    }
}

#[no_mangle]
pub extern "C" fn dealloc(_ptr: u32, _len: u32) {}

fn packed(bytes: &'static [u8]) -> u64 {
    let ptr = bytes.as_ptr() as u32;
    let len = bytes.len() as u32;
    ((ptr as u64) << 32) | (len as u64)
}

#[no_mangle]
pub extern "C" fn gkh_manifest() -> u64 {
    packed(MANIFEST.as_bytes())
}

#[no_mangle]
pub extern "C" fn gkh_init(_ptr: u32, _len: u32) -> u64 {
    packed(INIT.as_bytes())
}

#[no_mangle]
pub extern "C" fn gkh_call(_ptr: u32, _len: u32) -> u64 {
    let params = b"{\"argv\":[\"printf\",\"hello\"]}";
    let handle = unsafe { gkh_host_exec(params.as_ptr() as u32, params.len() as u32) };
    if handle > 0 {
        let len = unsafe { gkh_host_handle_len(handle) };
        let ptr = alloc(len);
        if ptr != 0 {
            unsafe {
                gkh_host_handle_read(handle, ptr, len);
            }
        }
        unsafe {
            gkh_host_handle_drop(handle);
        }
        packed(CALL_OK.as_bytes())
    } else {
        packed(CALL_ERR.as_bytes())
    }
}
