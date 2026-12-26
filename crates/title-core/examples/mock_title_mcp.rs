//! Host mock MCP server for E2E validation of `ps5-title-mcp`,
//! exercising the production `parse_title_list_args` and `send_title_list_page_mcp`
//! streaming serializer over a 40-title multi-root fixture.
use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use ps5_mcp_core::auth::{AuthGuard, AuthOutcome};
use ps5_mcp_core::http::{
    parse_content_length_header, parse_http_request_line, parse_pin_header, send_auth_failure,
    send_cors_preflight, send_pin_required, HttpMethod, HttpWriter,
};
use ps5_mcp_core::mcp::{handle_mcp_http, send_tool_text, McpServerInfo, McpToolHandler};
use ps5_title_core::{
    is_safe_dst_name, is_safe_title_path, is_safe_usb_src, parse_title_list_args,
    send_title_list_page_mcp, TitleEntryRef, TitleRootFilter, MCP_INSTRUCTIONS, MCP_TOOLS_JSON,
    VERSION,
};

struct OwnedTitle {
    root: TitleRootFilter,
    path: String,
    name: String,
}

struct MockTitle {
    fixture: Vec<OwnedTitle>,
}

impl MockTitle {
    fn new() -> Self {
        let mut fixture = Vec::new();
        // 20 titles in homebrew including UTF-8, quotes, backslashes, and a long 63+ byte name
        let specials = [
            "PPSA00001_Ação 🎮".to_string(),
            "PPSA00002_\"quoted\"_title".to_string(),
            "PPSA00003_back\\slash_title".to_string(),
            format!("PPSA00004_{}", "longname_".repeat(7)),
        ];
        for name in specials {
            fixture.push(OwnedTitle {
                root: TitleRootFilter::Homebrew,
                path: format!("/data/homebrew/{name}"),
                name,
            });
        }
        for i in 5..=20 {
            let name = format!("PPSA{i:05}");
            fixture.push(OwnedTitle {
                root: TitleRootFilter::Homebrew,
                path: format!("/data/homebrew/{name}"),
                name,
            });
        }
        // 20 titles in user_app (total 40 across roots)
        for i in 21..=40 {
            let name = format!("PPSA{i:05}");
            fixture.push(OwnedTitle {
                root: TitleRootFilter::UserApp,
                path: format!("/user/app/{name}"),
                name,
            });
        }
        Self { fixture }
    }
}

impl McpToolHandler for MockTitle {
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
                let filtered: Vec<TitleEntryRef<'_>> = self
                    .fixture
                    .iter()
                    .filter(|t| args.root == TitleRootFilter::All || t.root == args.root)
                    .map(|t| TitleEntryRef {
                        path: t.path.as_str(),
                        name: t.name.as_str(),
                        has_eboot: true,
                        has_param: true,
                        truncated: false,
                    })
                    .collect();
                let off = args.offset as usize;
                let lim = args.limit as usize;
                let slice = if off < filtered.len() {
                    &filtered[off..filtered.len().min(off + lim)]
                } else {
                    &[]
                };
                let has_more = off.saturating_add(lim) < filtered.len();
                let next_offset = if has_more {
                    Some(args.offset + slice.len() as u32)
                } else {
                    None
                };
                let _ = send_title_list_page_mcp(writer, id_raw, slice, has_more, next_offset);
            }
            "ps5_title_inspect" => {
                if !is_safe_title_path("/data/homebrew/PPSA99516") {
                    return send_tool_text(writer, id_raw, "Invalid path", true);
                }
                send_tool_text(
                    writer,
                    id_raw,
                    r#"{"ok":true,"title_id":"PPSA99516","content_version":"01.007.002","eboot_size":208566,"eboot_format":"PS5_SELF","libc_size":1284674,"icon0_size":3017}"#,
                    false,
                )
            }
            "ps5_title_verify_checksums" => send_tool_text(
                writer,
                id_raw,
                r#"{"ok":true,"files":[{"file":"eboot.bin","sha256":"be68d41581c8921652105c345c25f5d65e4d35fb87c16a51a16dca7b029023fa"}]}"#,
                false,
            ),
            "ps5_title_usb_list" => send_tool_text(
                writer,
                id_raw,
                r#"{"ok":true,"drives":[{"path":"/mnt/usb0","mounted":true,"free_bytes":16000000000}]}"#,
                false,
            ),
            "ps5_title_stage_from_usb" => {
                let ok = is_safe_usb_src("/mnt/usb0/PPSA99516") && is_safe_dst_name("PPSA99516");
                send_tool_text(
                    writer,
                    id_raw,
                    if ok {
                        r#"{"ok":true,"dry_run":true,"dst":"/data/homebrew/PPSA99516","files_count":4}"#
                    } else {
                        r#"{"ok":false}"#
                    },
                    !ok,
                )
            }
            _ => send_tool_text(writer, id_raw, "Unknown tool", true),
        }
    }
}

fn main() {
    let pin = env::args().nth(1).unwrap_or_else(|| "910200".into());
    let mut arr = [0u8; 6];
    arr.copy_from_slice(&pin.as_bytes()[..6]);
    let mut guard = AuthGuard::new(arr);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    println!("READY {port}");
    let _ = std::io::stdout().flush();
    let start = Instant::now();
    let mut handler = MockTitle::new();

    for stream in listener.incoming().flatten() {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let Ok(mut writer) = stream.try_clone() else { continue };
        let mut reader = BufReader::new(stream);
        let mut first = String::new();
        if reader.read_line(&mut first).unwrap_or(0) == 0 {
            continue;
        }
        let Some(req) = parse_http_request_line(&first) else { continue };
        let mut pin_hdr = String::new();
        let mut cl = 0usize;
        loop {
            let mut h = String::new();
            let n = reader.read_line(&mut h).unwrap_or(0);
            if n == 0 || h == "\r\n" || h == "\n" {
                break;
            }
            if let Some(p) = parse_pin_header(&h) {
                pin_hdr = p.to_string();
            } else if let Some(c) = parse_content_length_header(&h) {
                cl = c;
            }
        }
        let mut body = vec![0u8; cl];
        if cl > 0 && reader.read_exact(&mut body).is_err() {
            continue;
        }
        if req.method == HttpMethod::Options {
            send_cors_preflight(&mut writer);
        } else if req.path == "/mcp" {
            if req.method == HttpMethod::Get || req.method == HttpMethod::Delete {
                handle_mcp_http(req.method, "", &mut handler, &mut writer);
                continue;
            }
            if pin_hdr.is_empty() {
                send_pin_required(&mut writer);
                continue;
            }
            match guard.verify(pin_hdr.as_bytes(), start.elapsed().as_millis() as u64) {
                AuthOutcome::Accepted => {
                    handle_mcp_http(req.method, &String::from_utf8_lossy(&body), &mut handler, &mut writer);
                }
                other => send_auth_failure(&mut writer, other),
            }
        }
    }
}
