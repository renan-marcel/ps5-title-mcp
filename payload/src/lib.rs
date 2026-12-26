//! `ps5-titled` — Native `#![no_std]` Rust PS5 Title & USB Manager MCP Server.
//! Built on `renan-marcel/ps5-mcp-core` + `renan-marcel/PS5_PayloadSDK`.
#![cfg_attr(not(test), no_std)]

use core::ffi::{c_char, c_int};
use core::fmt::Write;

use ps5_mcp_core::buf::{write_json_escaped, StackBuf};
use ps5_mcp_core::http::HttpWriter;
use ps5_mcp_core::json::{json_get_bool, json_get_str, unescape_json_str};
use ps5_mcp_core::mcp::{send_tool_text, McpServerInfo, McpToolHandler};
use ps5_mcp_runtime::{run_daemon, DaemonConfig, Ps5McpApp};
use ps5_title_core::{
    is_safe_dst_name, is_safe_title_path, is_safe_usb_src, Sha256, DEFAULT_PORT, MCP_INSTRUCTIONS,
    MCP_TOOLS_JSON, VERSION,
};

const WEB_UI_HTML: &str = include_str!("web_ui.html");

#[repr(C)]
#[derive(Clone, Copy)]
struct Ps5TitleEntry {
    path: [u8; 240],
    name: [u8; 64],
    has_eboot: i32,
    has_param: i32,
}

impl Default for Ps5TitleEntry {
    fn default() -> Self {
        Self {
            path: [0; 240],
            name: [0; 64],
            has_eboot: 0,
            has_param: 0,
        }
    }
}

#[repr(C)]
#[derive(Default)]
struct Ps5UsbInfo {
    mounted: i32,
    total_bytes: u64,
    free_bytes: u64,
    top_entries: u32,
}

extern "C" {
    fn ps5_title_scan_dir(base: *const c_char, out: *mut Ps5TitleEntry, max_out: u32) -> u32;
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
    fw_buf: StackBuf<64>,
}

impl TitleApp {
    const fn new() -> Self {
        Self {
            fw_buf: StackBuf::new(),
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
                let root = json_get_str(arguments_json, "root").unwrap_or("all");
                let bases: &[&core::ffi::CStr] = match root {
                    "homebrew" => &[c"/data/homebrew"],
                    "usb0" => &[c"/mnt/usb0", c"/mnt/usb0/homebrew"],
                    "user_app" => &[c"/user/app"],
                    _ => &[c"/data/homebrew", c"/mnt/usb0", c"/mnt/usb0/homebrew", c"/user/app"],
                };
                let mut entries = [Ps5TitleEntry::default(); 16];
                let mut out = StackBuf::<3584>::new();
                let _ = out.write_str("{\"ok\":true,\"titles\":[");
                let mut total = 0usize;
                for &b in bases {
                    let n = unsafe { ps5_title_scan_dir(b.as_ptr(), entries.as_mut_ptr(), 16) } as usize;
                    for ent in entries.iter().take(n) {
                        if total > 0 {
                            let _ = out.write_str(",");
                        }
                        let _ = out.write_str("{\"path\":\"");
                        write_json_escaped(&mut out, cstr_from_bytes(&ent.path));
                        let _ = out.write_str("\",\"name\":\"");
                        write_json_escaped(&mut out, cstr_from_bytes(&ent.name));
                        let _ = write!(
                            out,
                            "\",\"has_eboot\":{},\"has_param\":{}}}",
                            ent.has_eboot != 0,
                            ent.has_param != 0
                        );
                        total += 1;
                        if total >= 24 {
                            break;
                        }
                    }
                    if total >= 24 {
                        break;
                    }
                }
                let _ = write!(out, "],\"count\":{}}}", total);
                send_tool_text(writer, id_raw, out.as_str(), false);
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
                let _ = write!(p_eboot, "{}/eboot.bin\0", path);
                let _ = write!(p_libc, "{}/sce_module/libc.prx\0", path);
                let _ = write!(p_icon, "{}/sce_sys/icon0.png\0", path);
                let _ = write!(p_param, "{}/sce_sys/param.json\0", path);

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

                let mut out = StackBuf::<768>::new();
                let _ = out.write_str("{\"ok\":true,\"path\":\"");
                write_json_escaped(&mut out, path);
                let _ = out.write_str("\",\"title_id\":\"");
                write_json_escaped(&mut out, tid);
                let _ = out.write_str("\",\"content_version\":\"");
                write_json_escaped(&mut out, cver);
                let _ = write!(
                    out,
                    "\",\"eboot_format\":\"{}\",\"eboot_size\":{},\"libc_size\":{},\"icon0_size\":{}}}",
                    fmt, eb_sz, lc_sz, ic_sz
                );
                send_tool_text(writer, id_raw, out.as_str(), false);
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
                let mut out = StackBuf::<1024>::new();
                let _ = out.write_str("{\"ok\":true,\"files\":[");
                let mut n = 0usize;
                for &sub in SUBS {
                    let mut fp = StackBuf::<256>::new();
                    let _ = write!(fp, "{}/{}\0", path, sub);
                    if let Some(hex) = sha256_file_hex(fp.as_bytes().as_ptr().cast()) {
                        if n > 0 {
                            let _ = out.write_str(",");
                        }
                        let hex_s = core::str::from_utf8(&hex).unwrap_or("");
                        let _ = write!(out, "{{\"file\":\"{}\",\"sha256\":\"{}\"}}", sub, hex_s);
                        n += 1;
                    }
                }
                let _ = out.write_str("]}");
                send_tool_text(writer, id_raw, out.as_str(), false);
            }
            "ps5_title_usb_list" => {
                const DRIVES: &[(&str, &core::ffi::CStr)] = &[
                    ("/mnt/usb0", c"/mnt/usb0"),
                    ("/mnt/usb1", c"/mnt/usb1"),
                    ("/mnt/usb2", c"/mnt/usb2"),
                    ("/mnt/usb3", c"/mnt/usb3"),
                ];
                let mut out = StackBuf::<1024>::new();
                let _ = out.write_str("{\"ok\":true,\"drives\":[");
                for (i, &(label, cpath)) in DRIVES.iter().enumerate() {
                    if i > 0 {
                        let _ = out.write_str(",");
                    }
                    let mut u = Ps5UsbInfo::default();
                    unsafe { ps5_title_usb_stat(cpath.as_ptr(), &mut u) };
                    let _ = write!(
                        out,
                        "{{\"path\":\"{}\",\"mounted\":{},\"total_bytes\":{},\"free_bytes\":{},\"top_entries\":{}}}",
                        label,
                        u.mounted != 0,
                        u.total_bytes,
                        u.free_bytes,
                        u.top_entries
                    );
                }
                let _ = out.write_str("]}");
                send_tool_text(writer, id_raw, out.as_str(), false);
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
                let _ = write!(dst_full, "/data/homebrew/{}\0", dst_name);
                let count = unsafe {
                    ps5_title_copy_core_files(
                        csrc.as_ptr().cast(),
                        dst_full.as_bytes().as_ptr().cast(),
                        if dry_run { 1 } else { 0 },
                    )
                };
                if count < 0 {
                    send_tool_text(writer, id_raw, "Failed to stage title files from USB", true);
                    return;
                }
                let mut out = StackBuf::<384>::new();
                let _ = write!(
                    out,
                    "{{\"ok\":true,\"dry_run\":{},\"dst\":\"/data/homebrew/{}\",\"files_count\":{}}}",
                    dry_run, dst_name, count
                );
                send_tool_text(writer, id_raw, out.as_str(), false);
            }
            _ => send_tool_text(writer, id_raw, "Unknown tool", true),
        }
    }
}

impl Ps5McpApp for TitleApp {
    fn status_json(&mut self, fw: &str, out: &mut StackBuf<512>) {
        self.fw_buf.clear();
        let _ = self.fw_buf.write_str(fw);
        let _ = out.write_str("{\"ok\":true,\"name\":\"ps5-titled\",\"version\":\"");
        let _ = out.write_str(VERSION);
        let _ = out.write_str("\",\"fw\":\"");
        write_json_escaped(out, fw);
        let _ = out.write_str("\"}");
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
