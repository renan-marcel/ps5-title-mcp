//! `ps5-titled` — Native `#![no_std]` Rust PS5 Title & USB Manager MCP Server.
//! Built on `renan-marcel/ps5-mcp-core` + `renan-marcel/PS5_PayloadSDK`.
#![cfg_attr(not(test), no_std)]

use core::ffi::{c_char, c_int};
use core::fmt::Write;

use ps5_mcp_core::buf::{write_json_escaped, StackBuf};
use ps5_mcp_core::http::HttpWriter;
use ps5_mcp_core::json::{json_get_bool, json_get_str, unescape_json_str};
use ps5_mcp_core::mcp::{
    send_streaming_tool_text_fn, send_tool_text, McpServerInfo, McpToolHandler,
};
use ps5_mcp_runtime::{run_daemon, DaemonConfig, Ps5McpApp, RuntimeFirmware};
use ps5_title_core::{
    is_safe_dst_name, is_safe_title_path, is_safe_usb_src, parse_title_list_args,
    send_title_list_page_mcp, Sha256, TitleEntryRef, TitleRootFilter, DEFAULT_PORT,
    MCP_INSTRUCTIONS, MCP_TOOLS_JSON, TITLE_LIST_MAX_LIMIT, VERSION,
};

const WEB_UI_HTML: &str = include_str!("web_ui.html");
const MAX_PAGE: usize = TITLE_LIST_MAX_LIMIT as usize;

#[repr(C)]
#[derive(Clone, Copy)]
struct Ps5TitleEntry {
    path: [u8; 256],
    name: [u8; 128],
    has_eboot: i32,
    has_param: i32,
    truncated: i32,
}

impl Default for Ps5TitleEntry {
    fn default() -> Self {
        Self {
            path: [0; 256],
            name: [0; 128],
            has_eboot: 0,
            has_param: 0,
            truncated: 0,
        }
    }
}

#[repr(C)]
#[derive(Default)]
struct Ps5TitlePageMeta {
    count: u32,
    has_more: i32,
    truncated_entries: u32,
}

#[repr(C)]
#[derive(Default)]
struct Ps5UsbInfo {
    mounted: i32,
    state: i32,
    error_errno: i32,
    dev_id: u64,
    total_bytes: u64,
    free_bytes: u64,
    top_entries: u32,
}

fn mount_state_str(code: i32) -> &'static str {
    match code {
        0 => "unmounted",
        1 => "mounted",
        2 => "capacity_error",
        _ => "stat_error",
    }
}

extern "C" {
    fn ps5_title_scan_page(
        roots: *const *const c_char,
        num_roots: u32,
        offset: u32,
        limit: u32,
        out: *mut Ps5TitleEntry,
        meta: *mut Ps5TitlePageMeta,
    ) -> i32;
    fn ps5_title_file_size(path: *const c_char) -> i64;
    fn ps5_title_read_head(path: *const c_char, buf: *mut u8, max_len: u32) -> i32;
    fn ps5_title_open_ro(path: *const c_char) -> i32;
    fn ps5_title_read_fd(fd: i32, buf: *mut u8, len: u32) -> i32;
    fn ps5_title_close_fd(fd: i32);
    fn ps5_title_usb_stat(mount_path: *const c_char, out: *mut Ps5UsbInfo);
    fn ps5_title_copy_core_files(src_dir: *const c_char, dst_dir: *const c_char, dry_run: i32) -> i32;
}

fn cstr_from_bytes(raw: &[u8]) -> &str {
    let n = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    core::str::from_utf8(&raw[..n]).unwrap_or("")
}

fn to_cpath(s: &str, out: &mut [u8; 256]) -> bool {
    let b = s.as_bytes();
    if b.len() >= out.len() {
        return false;
    }
    out[..b.len()].copy_from_slice(b);
    out[b.len()] = 0;
    true
}

fn sha256_file_hex(cpath: *const c_char) -> Option<[u8; 64]> {
    let fd = unsafe { ps5_title_open_ro(cpath) };
    if fd < 0 {
        return None;
    }
    let mut h = Sha256::new();
    let mut chunk = [0u8; 2048];
    loop {
        let n = unsafe { ps5_title_read_fd(fd, chunk.as_mut_ptr(), chunk.len() as u32) };
        if n <= 0 {
            break;
        }
        h.update(&chunk[..n as usize]);
    }
    unsafe { ps5_title_close_fd(fd) };
    Some(h.finalize_hex())
}

struct TitleApp {
    fw: RuntimeFirmware,
}

impl TitleApp {
    const fn new() -> Self {
        Self {
            fw: RuntimeFirmware::new(),
        }
    }
}

impl McpToolHandler for TitleApp {
    fn server_info(&self) -> McpServerInfo {
        McpServerInfo {
            name: "ps5-titled",
            version: VERSION,
            instructions: MCP_INSTRUCTIONS,
            tools_json: MCP_TOOLS_JSON,
        }
    }

    fn call_tool<W: HttpWriter>(
        &mut self,
        name: &str,
        arguments_json: &str,
        id_raw: &str,
        writer: &mut W,
    ) {
        match name {
            "ps5_title_list_installed" => {
                let args = match parse_title_list_args(arguments_json) {
                    Ok(a) => a,
                    Err(e) => {
                        send_tool_text(writer, id_raw, e.message(), true);
                        return;
                    }
                };
                let root_ptrs: [*const c_char; 4];
                let num_roots: u32 = match args.root {
                    TitleRootFilter::Homebrew => {
                        root_ptrs = [
                            c"/data/homebrew".as_ptr(),
                            core::ptr::null(),
                            core::ptr::null(),
                            core::ptr::null(),
                        ];
                        1
                    }
                    TitleRootFilter::Usb0 => {
                        root_ptrs = [
                            c"/mnt/usb0".as_ptr(),
                            c"/mnt/usb0/homebrew".as_ptr(),
                            core::ptr::null(),
                            core::ptr::null(),
                        ];
                        2
                    }
                    TitleRootFilter::UserApp => {
                        root_ptrs = [
                            c"/user/app".as_ptr(),
                            core::ptr::null(),
                            core::ptr::null(),
                            core::ptr::null(),
                        ];
                        1
                    }
                    TitleRootFilter::All => {
                        root_ptrs = [
                            c"/data/homebrew".as_ptr(),
                            c"/mnt/usb0".as_ptr(),
                            c"/mnt/usb0/homebrew".as_ptr(),
                            c"/user/app".as_ptr(),
                        ];
                        4
                    }
                };

                let mut entries = [Ps5TitleEntry::default(); MAX_PAGE];
                let mut meta = Ps5TitlePageMeta::default();
                let rc = unsafe {
                    ps5_title_scan_page(
                        root_ptrs.as_ptr(),
                        num_roots,
                        args.offset,
                        args.limit,
                        entries.as_mut_ptr(),
                        &mut meta,
                    )
                };
                if rc != 0 {
                    send_tool_text(writer, id_raw, "Failed to scan title roots", true);
                    return;
                }

                let count = (meta.count as usize).min(MAX_PAGE);
                let mut refs = [TitleEntryRef {
                    path: "",
                    name: "",
                    has_eboot: false,
                    has_param: false,
                    truncated: false,
                }; MAX_PAGE];
                for i in 0..count {
                    refs[i] = TitleEntryRef {
                        path: cstr_from_bytes(&entries[i].path),
                        name: cstr_from_bytes(&entries[i].name),
                        has_eboot: entries[i].has_eboot != 0,
                        has_param: entries[i].has_param != 0,
                        truncated: entries[i].truncated != 0,
                    };
                }
                let has_more = meta.has_more != 0;
                let next_offset = if has_more {
                    args.offset.checked_add(meta.count)
                } else {
                    None
                };
                let _ = send_title_list_page_mcp(
                    writer,
                    id_raw,
                    &refs[..count],
                    has_more,
                    next_offset,
                );
            }
            "ps5_title_inspect" => {
                let raw_p = json_get_str(arguments_json, "path").unwrap_or("");
                let mut dec = [0u8; 224];
                let path = unescape_json_str(raw_p, &mut dec);
                if !is_safe_title_path(path) {
                    send_tool_text(writer, id_raw, "Invalid or disallowed title path", true);
                    return;
                }
                let mut p_eboot = StackBuf::<256>::new();
                let mut p_libc = StackBuf::<256>::new();
                let mut p_icon = StackBuf::<256>::new();
                let mut p_param = StackBuf::<256>::new();
                if write!(p_eboot, "{}/eboot.bin\0", path).is_err()
                    || write!(p_libc, "{}/sce_module/libc.prx\0", path).is_err()
                    || write!(p_icon, "{}/sce_sys/icon0.png\0", path).is_err()
                    || write!(p_param, "{}/sce_sys/param.json\0", path).is_err()
                {
                    send_tool_text(writer, id_raw, "Title path too long", true);
                    return;
                }

                let eb_sz = unsafe { ps5_title_file_size(p_eboot.as_bytes().as_ptr().cast()) };
                let lc_sz = unsafe { ps5_title_file_size(p_libc.as_bytes().as_ptr().cast()) };
                let ic_sz = unsafe { ps5_title_file_size(p_icon.as_bytes().as_ptr().cast()) };

                let mut magic_buf = [0u8; 4];
                let mlen = unsafe {
                    ps5_title_read_head(p_eboot.as_bytes().as_ptr().cast(), magic_buf.as_mut_ptr(), 4)
                };
                let fmt = if mlen == 4 && magic_buf == [0x4F, 0x15, 0x3D, 0x1D] {
                    "PS5_SELF"
                } else if mlen == 4 && magic_buf == *b"\x7fELF" {
                    "ELF64"
                } else {
                    "UNKNOWN"
                };

                let mut param_buf = [0u8; 1536];
                let plen = unsafe {
                    ps5_title_read_head(
                        p_param.as_bytes().as_ptr().cast(),
                        param_buf.as_mut_ptr(),
                        param_buf.len() as u32,
                    )
                };
                let pstr = if plen > 0 {
                    core::str::from_utf8(&param_buf[..plen as usize]).unwrap_or("")
                } else {
                    ""
                };
                let tid = json_get_str(pstr, "titleId").unwrap_or("");
                let cver = json_get_str(pstr, "contentVersion").unwrap_or("");

                send_streaming_tool_text_fn(writer, id_raw, false, |out| {
                    out.write_str("{\"ok\":true,\"path\":\"")?;
                    write_json_escaped(out, path)?;
                    out.write_str("\",\"title_id\":\"")?;
                    write_json_escaped(out, tid)?;
                    out.write_str("\",\"content_version\":\"")?;
                    write_json_escaped(out, cver)?;
                    write!(
                        out,
                        "\",\"eboot_format\":\"{}\",\"eboot_size\":{},\"libc_size\":{},\"icon0_size\":{}}}",
                        fmt, eb_sz, lc_sz, ic_sz
                    )
                });
            }
            "ps5_title_verify_checksums" => {
                let raw_p = json_get_str(arguments_json, "path").unwrap_or("");
                let mut dec = [0u8; 224];
                let path = unescape_json_str(raw_p, &mut dec);
                if !is_safe_title_path(path) {
                    send_tool_text(writer, id_raw, "Invalid or disallowed title path", true);
                    return;
                }
                const SUBS: &[&str] = &[
                    "eboot.bin",
                    "sce_module/libc.prx",
                    "sce_sys/param.json",
                    "sce_sys/icon0.png",
                ];
                let mut digests: [Option<[u8; 64]>; 4] = [None; 4];
                for (i, &sub) in SUBS.iter().enumerate() {
                    let mut fp = StackBuf::<256>::new();
                    if write!(fp, "{}/{}\0", path, sub).is_ok() {
                        digests[i] = sha256_file_hex(fp.as_bytes().as_ptr().cast());
                    }
                }
                send_streaming_tool_text_fn(writer, id_raw, false, |out| {
                    out.write_str("{\"ok\":true,\"files\":[")?;
                    let mut n = 0usize;
                    for (i, &sub) in SUBS.iter().enumerate() {
                        if let Some(hex) = &digests[i] {
                            if n > 0 {
                                out.write_str(",")?;
                            }
                            let hex_s = core::str::from_utf8(hex).unwrap_or("");
                            write!(out, "{{\"file\":\"{}\",\"sha256\":\"{}\"}}", sub, hex_s)?;
                            n += 1;
                        }
                    }
                    out.write_str("]}")
                });
            }
            "ps5_title_usb_list" => {
                const DRIVES: &[(&str, &core::ffi::CStr)] = &[
                    ("/mnt/usb0", c"/mnt/usb0"),
                    ("/mnt/usb1", c"/mnt/usb1"),
                    ("/mnt/usb2", c"/mnt/usb2"),
                    ("/mnt/usb3", c"/mnt/usb3"),
                ];
                let mut stats: [Ps5UsbInfo; 4] = Default::default();
                for (i, &(_, cpath)) in DRIVES.iter().enumerate() {
                    unsafe { ps5_title_usb_stat(cpath.as_ptr(), &mut stats[i]) };
                }
                send_streaming_tool_text_fn(writer, id_raw, false, |out| {
                    out.write_str("{\"ok\":true,\"drives\":[")?;
                    for (i, &(label, _)) in DRIVES.iter().enumerate() {
                        if i > 0 {
                            out.write_str(",")?;
                        }
                        let u = &stats[i];
                        write!(
                            out,
                            "{{\"path\":\"{}\",\"mounted\":{},\"status\":\"{}\",\"error_errno\":{},\"total_bytes\":{},\"free_bytes\":{},\"top_entries\":{}}}",
                            label,
                            u.mounted != 0,
                            mount_state_str(u.state),
                            u.error_errno,
                            u.total_bytes,
                            u.free_bytes,
                            u.top_entries
                        )?;
                    }
                    out.write_str("]}")
                });
            }
            "ps5_title_stage_from_usb" => {
                let raw_src = json_get_str(arguments_json, "src_path").unwrap_or("");
                let raw_dst = json_get_str(arguments_json, "dst_name").unwrap_or("");
                let dry_run = json_get_bool(arguments_json, "dry_run").unwrap_or(true);
                let mut sdec = [0u8; 224];
                let mut ddec = [0u8; 80];
                let src = unescape_json_str(raw_src, &mut sdec);
                let dst_name = unescape_json_str(raw_dst, &mut ddec);
                if !is_safe_usb_src(src) || !is_safe_dst_name(dst_name) {
                    send_tool_text(writer, id_raw, "Invalid src_path (must be /mnt/usb*) or dst_name", true);
                    return;
                }
                let mut csrc = [0u8; 256];
                if !to_cpath(src, &mut csrc) {
                    send_tool_text(writer, id_raw, "src_path too long", true);
                    return;
                }
                let mut dst_full = StackBuf::<256>::new();
                if write!(dst_full, "/data/homebrew/{}\0", dst_name).is_err() {
                    send_tool_text(writer, id_raw, "dst_name too long", true);
                    return;
                }
                let count = unsafe {
                    ps5_title_copy_core_files(
                        csrc.as_ptr().cast(),
                        dst_full.as_bytes().as_ptr().cast(),
                        if dry_run { 1 } else { 0 },
                    )
                };
                if count < 0 {
                    send_tool_text(
                        writer,
                        id_raw,
                        "Failed to stage title files from USB (volume unmounted, stat error, disconnected/swapped during copy, or missing core files)",
                        true,
                    );
                    return;
                }
                send_streaming_tool_text_fn(writer, id_raw, false, |out| {
                    out.write_str("{\"ok\":true,\"dry_run\":")?;
                    write!(out, "{},\"dst\":\"/data/homebrew/", dry_run)?;
                    write_json_escaped(out, dst_name)?;
                    write!(out, "\",\"files_count\":{}}}", count)
                });
            }
            _ => send_tool_text(writer, id_raw, "Unknown tool", true),
        }
    }
}

impl Ps5McpApp for TitleApp {
    fn on_start(&mut self, fw: &str) {
        self.fw.set(fw);
    }

    fn firmware_str(&self) -> &str {
        self.fw.as_str()
    }

    fn status_json(&mut self, fw: &str, out: &mut StackBuf<512>) {
        let _ = (|| -> core::fmt::Result {
            out.write_str("{\"ok\":true,\"name\":\"ps5-titled\",\"version\":\"")?;
            write_json_escaped(out, VERSION)?;
            out.write_str("\",\"fw\":\"")?;
            write_json_escaped(out, fw)?;
            out.write_str("\"}")
        })();
    }

    fn web_ui_html(&self) -> Option<&'static str> {
        Some(WEB_UI_HTML)
    }
}

const CONFIG: DaemonConfig = DaemonConfig {
    app_name: "ps5-titled",
    version: VERSION,
    comm_prefix: c"ps5-titled",
    data_dir: c"/data/ps5-title-mcp",
    pin_path: c"/data/ps5-title-mcp/pin.txt",
    quiet_path: c"/data/ps5-title-mcp/quiet",
    default_port: DEFAULT_PORT,
};

#[cfg(not(test))]
#[no_mangle]
pub extern "C" fn main(
    argc: c_int,
    argv: *const *const c_char,
    _envp: *const *const c_char,
) -> c_int {
    let mut app = TitleApp::new();
    run_daemon(argc, argv, &CONFIG, &mut app)
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    extern "C" {
        fn abort() -> !;
    }
    unsafe { abort() }
}
