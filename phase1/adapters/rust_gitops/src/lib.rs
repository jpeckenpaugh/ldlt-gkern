#![no_std]

extern crate alloc;

use alloc::alloc::{alloc as rust_alloc, dealloc as rust_dealloc, GlobalAlloc, Layout};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

const PROTOCOL_VERSION: &str = "gkh-adapter/1.0";
const ADAPTER_ID: &str = "rust-gitops";

const MANIFEST_JSON: &str = r#"{"adapter":{"id":"rust-gitops","language":"rust","transport":"wasm-core"},"limits":{"max_output_bytes":1048576},"protocol_version":"gkh-adapter/1.0","requested_permissions":{"exec":["git"],"fs_read":[],"fs_write":[],"network":[]},"verbs":{"git_status":{"input_schema":{"additionalProperties":false,"properties":{"path":{"default":".","description":"Directory inside the workspace to run git status in.","minLength":1,"type":"string"}},"required":[],"type":"object"},"keywords":["git","status","repository","working tree","branch","dirty","changes"],"output_schema":{"additionalProperties":false,"properties":{"available":{"type":"boolean"},"error":{"type":"string"},"path":{"type":"string"},"status":{"type":"string"}},"required":["available","path","status"],"type":"object"},"required_permissions":{"exec":["git"],"fs_read":[],"fs_write":[],"network":[]},"summary":"git_status(path='.') -> read-only receipted git status (porcelain -b); path must be inside workspace"}}}"#;

#[link(wasm_import_module = "gkh")]
extern "C" {
    fn gkh_host_exec(ptr: u32, len: u32) -> u32;
    fn gkh_host_handle_len(handle: u32) -> u32;
    fn gkh_host_handle_read(handle: u32, ptr: u32, len: u32) -> u32;
    fn gkh_host_handle_drop(handle: u32);
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    core::arch::wasm32::unreachable()
}

// ---------------------------------------------------------------------------
// Allocator: simple first-fit, coalescing free-block heap over a static arena.
// Only uses memory.grow implicitly via the module's static linear memory.
// ---------------------------------------------------------------------------

const HEAP_SIZE: usize = 512 * 1024;
const BLOCK_HEADER: usize = 16;
const MIN_BLOCK: usize = 32;
const ALIGN: usize = 16;

#[repr(align(16))]
struct Heap {
    #[allow(dead_code)]
    data: [u8; HEAP_SIZE],
}

static mut HEAP: Heap = Heap {
    data: [0u8; HEAP_SIZE],
};

static HEAP_READY: AtomicBool = AtomicBool::new(false);

#[repr(C, align(16))]
struct BlockHeader {
    size: usize,
    free: bool,
}

struct GuestAllocator;

unsafe fn heap_base() -> *mut u8 {
    core::ptr::addr_of_mut!(HEAP) as *mut u8
}

unsafe fn heap_ready() {
    if !HEAP_READY.load(Ordering::Relaxed) {
        let base = heap_base();
        let header = base as *mut BlockHeader;
        (*header).size = HEAP_SIZE;
        (*header).free = true;
        HEAP_READY.store(true, Ordering::Relaxed);
    }
}

fn align_up(value: usize, alignment: usize) -> usize {
    (value + alignment - 1) & !(alignment - 1)
}

unsafe impl GlobalAlloc for GuestAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.align() > ALIGN {
            return ptr::null_mut();
        }
        heap_ready();
        let requested = match layout.size().checked_add(BLOCK_HEADER) {
            Some(v) => v,
            None => return ptr::null_mut(),
        };
        let needed = match align_up(requested, ALIGN) {
            n if n < MIN_BLOCK => MIN_BLOCK,
            n => n,
        };
        let base = heap_base();
        let end = base.add(HEAP_SIZE);
        let mut current = base;
        while current < end {
            let header = current as *mut BlockHeader;
            let size = (*header).size;
            if size == 0 {
                break;
            }
            let is_free = (*header).free;
            if is_free && size >= needed {
                let allocated = if size >= needed + MIN_BLOCK {
                    needed
                } else {
                    size
                };
                (*header).size = allocated;
                (*header).free = false;
                if allocated < size {
                    let next = current.add(allocated) as *mut BlockHeader;
                    ptr::write_bytes(next as *mut u8, 0, BLOCK_HEADER);
                    (*next).size = size - allocated;
                    (*next).free = true;
                }
                return current.add(BLOCK_HEADER);
            }
            current = current.add(size);
        }
        ptr::null_mut()
    }

    unsafe fn dealloc(&self, pointer: *mut u8, _layout: Layout) {
        if pointer.is_null() {
            return;
        }
        heap_ready();
        let base = heap_base();
        let end = base.add(HEAP_SIZE);
        let current = pointer.sub(BLOCK_HEADER) as *mut BlockHeader;
        let current_addr = current as *mut u8;
        if current_addr < base || current_addr >= end {
            return;
        }
        let mut scan = base;
        let mut previous: *mut BlockHeader = ptr::null_mut();
        while scan < current_addr {
            let header = scan as *mut BlockHeader;
            let size = (*header).size;
            if size == 0 {
                return;
            }
            previous = header;
            scan = scan.add(size);
        }
        if scan != current_addr {
            return;
        }
        (*current).free = true;
        let next_addr = current_addr.add((*current).size);
        if next_addr < end {
            let next = next_addr as *mut BlockHeader;
            if (*next).size != 0 && (*next).free {
                (*current).size += (*next).size;
                (*next).size = 0;
                (*next).free = false;
            }
        }
        if !previous.is_null() && (*previous).free {
            (*previous).size += (*current).size;
            (*current).size = 0;
            (*current).free = false;
        }
    }
}

#[global_allocator]
static ALLOCATOR: GuestAllocator = GuestAllocator;

// ---------------------------------------------------------------------------
// Minimal JSON value, parser and canonical (Python-compatible ASCII) writer.
// ---------------------------------------------------------------------------

enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Arr(Vec<Value>),
    Obj(BTreeMap<String, Value>),
}

fn as_obj(value: &Value) -> Option<&BTreeMap<String, Value>> {
    if let Value::Obj(map) = value {
        Some(map)
    } else {
        None
    }
}

fn as_str(value: &Value) -> Option<&str> {
    if let Value::Str(text) = value {
        Some(text.as_str())
    } else {
        None
    }
}

fn as_i64(value: &Value) -> Option<i64> {
    if let Value::Int(number) = value {
        Some(*number)
    } else {
        None
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\n' | b'\r' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn parse_value(&mut self) -> Result<Value, ()> {
        self.skip_ws();
        if self.pos >= self.bytes.len() {
            return Err(());
        }
        match self.bytes[self.pos] {
            b'"' => Ok(Value::Str(self.parse_string()?)),
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b't' => {
                if self.bytes[self.pos..].starts_with(b"true") {
                    self.pos += 4;
                    Ok(Value::Bool(true))
                } else {
                    Err(())
                }
            }
            b'f' => {
                if self.bytes[self.pos..].starts_with(b"false") {
                    self.pos += 5;
                    Ok(Value::Bool(false))
                } else {
                    Err(())
                }
            }
            b'n' => {
                if self.bytes[self.pos..].starts_with(b"null") {
                    self.pos += 4;
                    Ok(Value::Null)
                } else {
                    Err(())
                }
            }
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(()),
        }
    }

    fn hex4(&self, start: usize) -> Option<u16> {
        if start + 4 > self.bytes.len() {
            return None;
        }
        let mut value: u16 = 0;
        for index in 0..4 {
            let byte = self.bytes[start + index];
            let digit = match byte {
                b'0'..=b'9' => (byte - b'0') as u16,
                b'a'..=b'f' => (byte - b'a' + 10) as u16,
                b'A'..=b'F' => (byte - b'A' + 10) as u16,
                _ => return None,
            };
            value = value * 16 + digit;
        }
        Some(value)
    }

    fn parse_string(&mut self) -> Result<String, ()> {
        if self.pos >= self.bytes.len() || self.bytes[self.pos] != b'"' {
            return Err(());
        }
        self.pos += 1;
        let mut out: Vec<u8> = Vec::new();
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            self.pos += 1;
            if byte == b'"' {
                return String::from_utf8(out).map_err(|_| ());
            }
            if byte == b'\\' {
                if self.pos >= self.bytes.len() {
                    return Err(());
                }
                let escape = self.bytes[self.pos];
                self.pos += 1;
                match escape {
                    b'"' => out.push(b'"'),
                    b'\\' => out.push(b'\\'),
                    b'/' => out.push(b'/'),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0c),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'u' => {
                        let first = self.hex4(self.pos).ok_or(())?;
                        self.pos += 4;
                        let scalar: u32 = if (0xD800..=0xDBFF).contains(&first) {
                            if self.pos + 6 > self.bytes.len()
                                || self.bytes[self.pos] != b'\\'
                                || self.bytes[self.pos + 1] != b'u'
                            {
                                return Err(());
                            }
                            let second = self.hex4(self.pos + 2).ok_or(())?;
                            if !(0xDC00..=0xDFFF).contains(&second) {
                                return Err(());
                            }
                            self.pos += 6;
                            0x10000
                                + (((first as u32 - 0xD800) << 10) | (second as u32 - 0xDC00))
                        } else if (0xDC00..=0xDFFF).contains(&first) {
                            return Err(());
                        } else {
                            first as u32
                        };
                        let ch = char::from_u32(scalar).ok_or(())?;
                        let mut encoded = [0u8; 4];
                        let text = ch.encode_utf8(&mut encoded);
                        out.extend_from_slice(text.as_bytes());
                    }
                    _ => return Err(()),
                }
                continue;
            }
            if byte < 0x20 {
                return Err(());
            }
            out.push(byte);
        }
        Err(())
    }

    fn parse_number(&mut self) -> Result<Value, ()> {
        let start = self.pos;
        if self.bytes[self.pos] == b'-' {
            self.pos += 1;
        }
        let digit_start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos == digit_start {
            return Err(());
        }
        if self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'.' | b'e' | b'E' => return Err(()),
                _ => {}
            }
        }
        let text = core::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| ())?;
        let number = text.parse::<i64>().map_err(|_| ())?;
        Ok(Value::Int(number))
    }

    fn parse_array(&mut self) -> Result<Value, ()> {
        self.pos += 1;
        let mut items: Vec<Value> = Vec::new();
        self.skip_ws();
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b']' {
            self.pos += 1;
            return Ok(Value::Arr(items));
        }
        loop {
            let value = self.parse_value()?;
            items.push(value);
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return Err(());
            }
            match self.bytes[self.pos] {
                b',' => {
                    self.pos += 1;
                    self.skip_ws();
                }
                b']' => {
                    self.pos += 1;
                    return Ok(Value::Arr(items));
                }
                _ => return Err(()),
            }
        }
    }

    fn parse_object(&mut self) -> Result<Value, ()> {
        self.pos += 1;
        let mut map: BTreeMap<String, Value> = BTreeMap::new();
        self.skip_ws();
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'}' {
            self.pos += 1;
            return Ok(Value::Obj(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.pos >= self.bytes.len() || self.bytes[self.pos] != b':' {
                return Err(());
            }
            self.pos += 1;
            let value = self.parse_value()?;
            map.insert(key, value);
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return Err(());
            }
            match self.bytes[self.pos] {
                b',' => {
                    self.pos += 1;
                    self.skip_ws();
                }
                b'}' => {
                    self.pos += 1;
                    return Ok(Value::Obj(map));
                }
                _ => return Err(()),
            }
        }
    }
}

fn parse_json(bytes: &[u8]) -> Result<Value, ()> {
    let mut parser = Parser { bytes, pos: 0 };
    parser.skip_ws();
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != bytes.len() {
        return Err(());
    }
    Ok(value)
}

fn push_u_escape(out: &mut String, code: u16) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push_str("\\u");
    out.push(HEX[((code >> 12) & 0x0f) as usize] as char);
    out.push(HEX[((code >> 8) & 0x0f) as usize] as char);
    out.push(HEX[((code >> 4) & 0x0f) as usize] as char);
    out.push(HEX[(code & 0x0f) as usize] as char);
}

fn write_json_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        let code = ch as u32;
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ if code < 0x20 || code > 0x7e => {
                if code <= 0xffff {
                    push_u_escape(out, code as u16);
                } else {
                    let adjusted = code - 0x10000;
                    let high = 0xD800 + (adjusted >> 10) as u16;
                    let low = 0xDC00 + (adjusted & 0x3ff) as u16;
                    push_u_escape(out, high);
                    push_u_escape(out, low);
                }
            }
            _ => out.push(ch),
        }
    }
    out.push('"');
}

fn canonical_write(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Int(number) => {
            let _ = write!(out, "{}", number);
        }
        Value::Str(text) => write_json_string(text, out),
        Value::Arr(items) => {
            out.push('[');
            let mut first = true;
            for item in items {
                if !first {
                    out.push(',');
                }
                first = false;
                canonical_write(item, out);
            }
            out.push(']');
        }
        Value::Obj(map) => {
            out.push('{');
            let mut first = true;
            for (key, item) in map.iter() {
                if !first {
                    out.push(',');
                }
                first = false;
                write_json_string(key, out);
                out.push(':');
                canonical_write(item, out);
            }
            out.push('}');
        }
    }
}

fn encode_error(code: &str, message: &str) -> String {
    let mut error = BTreeMap::new();
    error.insert(String::from("code"), Value::Str(String::from(code)));
    error.insert(String::from("message"), Value::Str(String::from(message)));
    let mut root = BTreeMap::new();
    root.insert(String::from("ok"), Value::Bool(false));
    root.insert(String::from("error"), Value::Obj(error));
    let mut out = String::new();
    canonical_write(&Value::Obj(root), &mut out);
    out
}

fn encode_payload(payload: Value) -> String {
    let mut root = BTreeMap::new();
    root.insert(String::from("ok"), Value::Bool(true));
    root.insert(String::from("payload"), payload);
    let mut out = String::new();
    canonical_write(&Value::Obj(root), &mut out);
    out
}

// ---------------------------------------------------------------------------
// ABI exports and host callback bridge.
// ---------------------------------------------------------------------------

fn pack(pointer: *mut u8, len: usize) -> u64 {
    if pointer.is_null() || len == 0 {
        return 0;
    }
    let address = pointer as usize as u32;
    ((address as u64) << 32) | ((len as u32) as u64)
}

fn make_out(text: &str) -> u64 {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return 0;
    }
    let layout = match Layout::from_size_align(bytes.len(), 1) {
        Ok(layout) => layout,
        Err(_) => return 0,
    };
    unsafe {
        let pointer = rust_alloc(layout);
        if pointer.is_null() {
            return 0;
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len());
        pack(pointer, bytes.len())
    }
}

unsafe fn read_input(pointer: u32, len: u32) -> Result<&'static [u8], ()> {
    if pointer == 0 {
        if len == 0 {
            return Ok(&[]);
        }
        return Err(());
    }
    let size = len as usize;
    if size > 16 * 1024 * 1024 {
        return Err(());
    }
    Ok(core::slice::from_raw_parts(pointer as *const u8, size))
}

#[no_mangle]
pub extern "C" fn alloc(len: u32) -> u32 {
    if len == 0 {
        return 0;
    }
    let layout = match Layout::from_size_align(len as usize, 1) {
        Ok(layout) => layout,
        Err(_) => return 0,
    };
    unsafe { rust_alloc(layout) as usize as u32 }
}

#[no_mangle]
pub extern "C" fn dealloc(pointer: u32, len: u32) {
    if pointer == 0 {
        return;
    }
    let size = if len == 0 { 1 } else { len as usize };
    let layout = unsafe { Layout::from_size_align_unchecked(size, 1) };
    unsafe {
        rust_dealloc(pointer as *mut u8, layout);
    }
}

#[no_mangle]
pub extern "C" fn gkh_manifest() -> u64 {
    make_out(MANIFEST_JSON)
}

#[no_mangle]
pub extern "C" fn gkh_init(pointer: u32, len: u32) -> u64 {
    let output = match unsafe { read_input(pointer, len) } {
        Ok(bytes) => handle_init(bytes),
        Err(_) => encode_error("PROTOCOL_ERROR", "invalid input memory range"),
    };
    make_out(&output)
}

#[no_mangle]
pub extern "C" fn gkh_call(pointer: u32, len: u32) -> u64 {
    let output = match unsafe { read_input(pointer, len) } {
        Ok(bytes) => handle_call(bytes),
        Err(_) => encode_error("PROTOCOL_ERROR", "invalid input memory range"),
    };
    make_out(&output)
}

static INITIALIZED: AtomicBool = AtomicBool::new(false);

fn handle_init(input: &[u8]) -> String {
    let value = match parse_json(input) {
        Ok(value) => value,
        Err(_) => return encode_error("PROTOCOL_ERROR", "malformed initialize JSON"),
    };
    let object = match as_obj(&value) {
        Some(object) => object,
        None => return encode_error("PROTOCOL_ERROR", "initialize params must be an object"),
    };
    match object.get("protocol_version").and_then(as_str) {
        Some(version) if version == PROTOCOL_VERSION => {}
        _ => return encode_error("PROTOCOL_ERROR", "unsupported protocol_version"),
    }
    INITIALIZED.store(true, Ordering::Relaxed);
    let mut root = BTreeMap::new();
    root.insert(String::from("ok"), Value::Bool(true));
    root.insert(
        String::from("protocol_version"),
        Value::Str(String::from(PROTOCOL_VERSION)),
    );
    root.insert(
        String::from("adapter_id"),
        Value::Str(String::from(ADAPTER_ID)),
    );
    let mut out = String::new();
    canonical_write(&Value::Obj(root), &mut out);
    out
}

unsafe fn call_host_exec(params: &str) -> Result<Vec<u8>, (String, String)> {
    let handle = gkh_host_exec(params.as_ptr() as u32, params.len() as u32);
    if handle == 0 {
        return Err((
            String::from("ADAPTER_ERROR"),
            String::from("host exec returned no handle"),
        ));
    }
    let len = gkh_host_handle_len(handle);
    if len == 0 {
        gkh_host_handle_drop(handle);
        return Err((
            String::from("ADAPTER_ERROR"),
            String::from("empty host exec response"),
        ));
    }
    let mut buffer: Vec<u8> = Vec::new();
    if buffer.try_reserve_exact(len as usize).is_err() {
        gkh_host_handle_drop(handle);
        return Err((
            String::from("LIMIT_EXCEEDED"),
            String::from("guest memory exhausted reading host exec response"),
        ));
    }
    buffer.resize(len as usize, 0);
    let mut offset: u32 = 0;
    while offset < len {
        let remaining = len - offset;
        let destination = buffer.as_mut_ptr().add(offset as usize) as usize as u32;
        let copied = gkh_host_handle_read(handle, destination, remaining);
        if copied == 0 {
            break;
        }
        if copied >= remaining {
            offset = len;
            break;
        }
        offset += copied;
    }
    gkh_host_handle_drop(handle);
    if offset != len {
        return Err((
            String::from("ADAPTER_ERROR"),
            String::from("short read from host exec handle"),
        ));
    }
    Ok(buffer)
}

fn perform_git_status(path: &str) -> Result<Value, (String, String)> {
    let mut argv: Vec<Value> = Vec::new();
    argv.push(Value::Str(String::from("git")));
    argv.push(Value::Str(String::from("status")));
    argv.push(Value::Str(String::from("--porcelain")));
    argv.push(Value::Str(String::from("-b")));
    let mut params = BTreeMap::new();
    params.insert(String::from("argv"), Value::Arr(argv));
    params.insert(String::from("cwd"), Value::Str(String::from(path)));
    let mut params_json = String::new();
    canonical_write(&Value::Obj(params), &mut params_json);

    let response_bytes = unsafe { call_host_exec(&params_json) }?;
    let response_value = parse_json(&response_bytes).map_err(|_| {
        (
            String::from("ADAPTER_ERROR"),
            String::from("malformed host exec response JSON"),
        )
    })?;
    let response_object = as_obj(&response_value).ok_or_else(|| {
        (
            String::from("ADAPTER_ERROR"),
            String::from("host exec response must be an object"),
        )
    })?;
    let ok = match response_object.get("ok") {
        Some(Value::Bool(flag)) => *flag,
        _ => {
            return Err((
                String::from("ADAPTER_ERROR"),
                String::from("host exec response missing ok"),
            ))
        }
    };
    if !ok {
        let error_object = response_object
            .get("error")
            .and_then(as_obj)
            .ok_or_else(|| {
                (
                    String::from("ADAPTER_ERROR"),
                    String::from("host exec error envelope missing error object"),
                )
            })?;
        let code = error_object
            .get("code")
            .and_then(as_str)
            .ok_or_else(|| {
                (
                    String::from("ADAPTER_ERROR"),
                    String::from("host exec error envelope missing code"),
                )
            })?
            .to_string();
        let message = error_object
            .get("message")
            .and_then(as_str)
            .unwrap_or("host exec failed")
            .to_string();
        return Err((code, message));
    }
    let receipt = response_object
        .get("receipt")
        .and_then(as_obj)
        .ok_or_else(|| {
            (
                String::from("ADAPTER_ERROR"),
                String::from("host exec response missing receipt"),
            )
        })?;
    let returncode = receipt
        .get("returncode")
        .and_then(as_i64)
        .ok_or_else(|| {
            (
                String::from("ADAPTER_ERROR"),
                String::from("receipt missing integer returncode"),
            )
        })?;
    let stdout = receipt
        .get("stdout")
        .and_then(as_str)
        .ok_or_else(|| {
            (
                String::from("ADAPTER_ERROR"),
                String::from("receipt missing string stdout"),
            )
        })?
        .to_string();
    let stderr = receipt
        .get("stderr")
        .and_then(as_str)
        .ok_or_else(|| {
            (
                String::from("ADAPTER_ERROR"),
                String::from("receipt missing string stderr"),
            )
        })?
        .to_string();

    let mut payload = BTreeMap::new();
    payload.insert(
        String::from("available"),
        Value::Bool(returncode == 0),
    );
    payload.insert(
        String::from("path"),
        Value::Str(String::from(path)),
    );
    payload.insert(String::from("status"), Value::Str(stdout));
    if returncode != 0 {
        let error_text = if stderr.is_empty() {
            String::from("git status failed")
        } else {
            stderr
        };
        payload.insert(String::from("error"), Value::Str(error_text));
    }
    Ok(Value::Obj(payload))
}

fn handle_call(input: &[u8]) -> String {
    let value = match parse_json(input) {
        Ok(value) => value,
        Err(_) => return encode_error("PROTOCOL_ERROR", "malformed invoke JSON"),
    };
    let object = match as_obj(&value) {
        Some(object) => object,
        None => return encode_error("PROTOCOL_ERROR", "invoke request must be an object"),
    };
    if !INITIALIZED.load(Ordering::Relaxed) {
        return encode_error("PROTOCOL_ERROR", "invoke before initialize");
    }
    match object.get("protocol_version").and_then(as_str) {
        Some(version) if version == PROTOCOL_VERSION => {}
        _ => return encode_error("PROTOCOL_ERROR", "unsupported protocol_version"),
    }
    let verb = match object.get("verb").and_then(as_str) {
        Some(verb) => verb,
        None => return encode_error("PROTOCOL_ERROR", "invoke verb must be a string"),
    };
    if verb != "git_status" {
        return encode_error("UNKNOWN_VERB", &format!("unknown verb: {}", verb));
    }
    let args = match object.get("args") {
        Some(Value::Obj(map)) => map,
        _ => return encode_error("INVALID_ARGS", "args must be a JSON object"),
    };
    for key in args.keys() {
        if key != "path" {
            return encode_error("INVALID_ARGS", &format!("unknown args key: {}", key));
        }
    }
    let path = match args.get("path") {
        None => String::from("."),
        Some(Value::Str(text)) if !text.is_empty() && !text.contains('\0') => text.clone(),
        Some(_) => {
            return encode_error(
                "INVALID_ARGS",
                "path must be a non-empty string without NUL",
            )
        }
    };
    match perform_git_status(&path) {
        Ok(payload) => encode_payload(payload),
        Err((code, message)) => encode_error(&code, &message),
    }
}
