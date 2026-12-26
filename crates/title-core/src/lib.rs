//! `ps5-title-core` — Zero-allocation `#![no_std]` PS5 native title path guardrails,
//! streaming SHA-256 hasher, paginated title list serializer, and MCP tool catalog.
//!
//! SPDX-License-Identifier: GPL-3.0-only
#![cfg_attr(not(feature = "std"), no_std)]

use ps5_mcp_core::buf::write_json_escaped;
use ps5_mcp_core::http::HttpWriter;
use ps5_mcp_core::json::{json_get_raw, json_unquote};
use ps5_mcp_core::mcp::send_streaming_tool_text_fn;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_PORT: u16 = 9102;

/// Default number of title entries returned per `ps5_title_list_installed` page.
pub const TITLE_LIST_DEFAULT_LIMIT: u32 = 12;
/// Maximum number of title entries per page, bounded by fixed on-console stack budget
/// (`(32 + 1) * sizeof(Ps5TitleEntry)` ≈ 13 KiB, zero heap).
pub const TITLE_LIST_MAX_LIMIT: u32 = 32;

pub const MCP_INSTRUCTIONS: &str = "Native no_std Rust PS5 on-console native title (PPSAxxxxx) & USB manager. Use ps5_title_list_installed (with optional root, offset >= 0, and limit 1..32, default 12; deterministic order by root then UTF-8 name) to scan /data/homebrew, /mnt/usb0, /mnt/usb0/homebrew, and /user/app for titles; ps5_title_inspect to parse param.json and verify eboot.bin/libc.prx/icon0.png; ps5_title_verify_checksums to compute pure-Rust SHA-256 digests on-console; ps5_title_usb_list to inspect /mnt/usb0..3 drives; and ps5_title_stage_from_usb to copy a validated USB title into /data/homebrew ready for ShadowMountPlus.";

pub const MCP_TOOLS_JSON: &str = r#"[
{"name":"ps5_title_list_installed","description":"Scans /data/homebrew, /mnt/usb0, /mnt/usb0/homebrew, and /user/app for PS5 titles in deterministic order (root order, then UTF-8 name ascending) with offset/limit pagination (default limit=12, max=32). Returns ok, titles, count, has_more, and next_offset (null on the last page).","annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","properties":{"root":{"type":"string","enum":["all","homebrew","usb0","user_app"],"default":"all"},"offset":{"type":"integer","minimum":0,"default":0,"description":"Zero-based number of matching titles to skip across the filtered roots."},"limit":{"type":"integer","minimum":1,"maximum":32,"default":12,"description":"Maximum number of titles to return in this page (1..32, bounded by no_std stack budget)."}}}},
{"name":"ps5_title_inspect","description":"Inspects a PS5 title directory inside allowed roots (/data, /mnt/usb0, /mnt/usb1, /user/app): reads param.json metadata and checks eboot.bin (ELF/SELF magic), libc.prx, and icon0.png sizes.","annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","required":["path"],"properties":{"path":{"type":"string","description":"Absolute title directory path (e.g. /data/homebrew/PPSA99516)."}}}},
{"name":"ps5_title_verify_checksums","description":"Computes pure-Rust no_std SHA-256 digests on-console for eboot.bin, sce_module/libc.prx, sce_sys/param.json, and sce_sys/icon0.png.","annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","required":["path"],"properties":{"path":{"type":"string"}}}},
{"name":"ps5_title_usb_list","description":"Lists USB drive mountpoints (/mnt/usb0 through /mnt/usb3) comparing st_dev against /mnt to distinguish unmounted empty mountpoints, mounted volumes, stat errors, and capacity read failures.","annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","properties":{}}},
{"name":"ps5_title_stage_from_usb","description":"Copies a validated title directory from a mounted /mnt/usb0..3 volume into /data/homebrew/<dst_name> (re-validating mount device before and during copy; supports dry_run=true).","annotations":{"readOnlyHint":false,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},"inputSchema":{"type":"object","required":["src_path","dst_name"],"properties":{"src_path":{"type":"string","description":"Source title path under /mnt/usb0..3."},"dst_name":{"type":"string","description":"Destination folder name under /data/homebrew (e.g. PPSA99516)."},"dry_run":{"type":"boolean","default":true}}}}
]"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleRootFilter {
    All,
    Homebrew,
    Usb0,
    UserApp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitleListArgs {
    pub root: TitleRootFilter,
    pub offset: u32,
    pub limit: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleListArgError {
    InvalidRoot,
    InvalidOffset,
    InvalidLimit,
}

impl TitleListArgError {
    pub const fn message(self) -> &'static str {
        match self {
            Self::InvalidRoot => "Invalid 'root': expected one of \"all\", \"homebrew\", \"usb0\", \"user_app\"",
            Self::InvalidOffset => "Invalid 'offset': expected non-negative integer >= 0",
            Self::InvalidLimit => "Invalid 'limit': expected integer between 1 and 32",
        }
    }
}

fn parse_strict_u32(raw: &str) -> Option<u32> {
    let t = raw.trim();
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    t.parse::<u32>().ok()
}

/// Strictly validates `root`, `offset`, and `limit` arguments for `ps5_title_list_installed`.
pub fn parse_title_list_args(arguments_json: &str) -> Result<TitleListArgs, TitleListArgError> {
    let root = match json_get_raw(arguments_json, "root") {
        None | Some("null") => TitleRootFilter::All,
        Some(raw) => match json_unquote(raw) {
            Some("all") => TitleRootFilter::All,
            Some("homebrew") => TitleRootFilter::Homebrew,
            Some("usb0") => TitleRootFilter::Usb0,
            Some("user_app") => TitleRootFilter::UserApp,
            _ => return Err(TitleListArgError::InvalidRoot),
        },
    };

    let offset = match json_get_raw(arguments_json, "offset") {
        None | Some("null") => 0,
        Some(raw) => parse_strict_u32(raw).ok_or(TitleListArgError::InvalidOffset)?,
    };

    let limit = match json_get_raw(arguments_json, "limit") {
        None | Some("null") => TITLE_LIST_DEFAULT_LIMIT,
        Some(raw) => {
            let v = parse_strict_u32(raw).ok_or(TitleListArgError::InvalidLimit)?;
            if v == 0 || v > TITLE_LIST_MAX_LIMIT {
                return Err(TitleListArgError::InvalidLimit);
            }
            v
        }
    };

    Ok(TitleListArgs {
        root,
        offset,
        limit,
    })
}

/// Borrowed immutable view of one title entry for two-pass streaming serialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitleEntryRef<'a> {
    pub path: &'a str,
    pub name: &'a str,
    pub has_eboot: bool,
    pub has_param: bool,
    pub truncated: bool,
}

/// Streams a paginated `ps5_title_list_installed` MCP response in two passes over an
/// immutable slice of title entries (zero heap, no intermediate JSON buffer cap).
pub fn send_title_list_page_mcp<W: HttpWriter>(
    writer: &mut W,
    id_raw: &str,
    entries: &[TitleEntryRef<'_>],
    has_more: bool,
    next_offset: Option<u32>,
) -> bool {
    let truncated_count = entries.iter().filter(|e| e.truncated).count();
    send_streaming_tool_text_fn(writer, id_raw, false, |out| {
        out.write_str("{\"ok\":true,\"titles\":[")?;
        for (i, ent) in entries.iter().enumerate() {
            if i > 0 {
                out.write_str(",")?;
            }
            out.write_str("{\"path\":\"")?;
            write_json_escaped(out, ent.path)?;
            out.write_str("\",\"name\":\"")?;
            write_json_escaped(out, ent.name)?;
            write!(
                out,
                "\",\"has_eboot\":{},\"has_param\":{}",
                ent.has_eboot, ent.has_param
            )?;
            if ent.truncated {
                out.write_str(",\"truncated\":true")?;
            }
            out.write_str("}")?;
        }
        write!(
            out,
            "],\"count\":{},\"has_more\":{},\"next_offset\":",
            entries.len(),
            has_more
        )?;
        match next_offset {
            Some(next) if has_more => write!(out, "{}", next)?,
            _ => out.write_str("null")?,
        }
        if truncated_count > 0 {
            write!(out, ",\"truncated_entries\":{}", truncated_count)?;
        }
        out.write_str("}")
    })
}

/// Validates that an absolute title path sits strictly under an allowed prefix,
/// contains no `..`, NUL, or `pin.txt` segments.
pub fn is_safe_title_path(path: &str) -> bool {
    if path.is_empty() || path.len() > 220 || path.bytes().any(|b| b == 0 || b == b'\\') {
        return false;
    }
    let allowed = path.starts_with("/data/")
        || path.starts_with("/mnt/usb0")
        || path.starts_with("/mnt/usb1")
        || path.starts_with("/mnt/usb2")
        || path.starts_with("/mnt/usb3")
        || path.starts_with("/user/app");
    if !allowed {
        return false;
    }
    for seg in path.split('/') {
        if seg == ".." || seg == "pin.txt" {
            return false;
        }
    }
    true
}

pub fn is_safe_usb_src(path: &str) -> bool {
    is_safe_title_path(path) && path.starts_with("/mnt/usb")
}

pub fn is_safe_dst_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Pure-Rust zero-allocation streaming SHA-256 (`#![no_std]`).
pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub const fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        let add = [a, b, c, d, e, f, g, h];
        for (dst, v) in self.state.iter_mut().zip(add.iter()) {
            *dst = dst.wrapping_add(*v);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let blk = self.buf;
                self.compress(&blk);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut blk = [0u8; 64];
            blk.copy_from_slice(&data[..64]);
            self.compress(&blk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize_hex(mut self) -> [u8; 64] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let blk = self.buf;
            self.compress(&blk);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let blk = self.buf;
        self.compress(&blk);

        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = [0u8; 64];
        for (i, word) in self.state.iter().enumerate() {
            for (j, byte) in word.to_be_bytes().iter().enumerate() {
                let pos = (i * 4 + j) * 2;
                out[pos] = HEX[(byte >> 4) as usize];
                out[pos + 1] = HEX[(byte & 0xF) as usize];
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ps5_mcp_core::http::parse_content_length_header;

    #[test]
    fn guardrails_block_traversal_and_pin() {
        assert!(is_safe_title_path("/data/homebrew/PPSA99516"));
        assert!(is_safe_usb_src("/mnt/usb0/PPSA99516"));
        assert!(!is_safe_title_path("/data/homebrew/../pin.txt"));
        assert!(!is_safe_title_path("/etc/passwd"));
        assert!(is_safe_dst_name("PPSA99516"));
        assert!(!is_safe_dst_name("../evil"));
    }

    #[test]
    fn sha256_matches_nist_abc_vector() {
        let mut h = Sha256::new();
        h.update(b"abc");
        let hex = h.finalize_hex();
        assert_eq!(
            core::str::from_utf8(&hex).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn validates_pagination_args_strictly() {
        assert_eq!(
            parse_title_list_args("{}"),
            Ok(TitleListArgs {
                root: TitleRootFilter::All,
                offset: 0,
                limit: 12,
            })
        );
        assert_eq!(
            parse_title_list_args(r#"{"root":"homebrew","offset":24,"limit":32}"#),
            Ok(TitleListArgs {
                root: TitleRootFilter::Homebrew,
                offset: 24,
                limit: 32,
            })
        );
        assert_eq!(
            parse_title_list_args(r#"{"root":"bogus"}"#),
            Err(TitleListArgError::InvalidRoot)
        );
        assert_eq!(
            parse_title_list_args(r#"{"offset":-1}"#),
            Err(TitleListArgError::InvalidOffset)
        );
        assert_eq!(
            parse_title_list_args(r#"{"offset":1.5}"#),
            Err(TitleListArgError::InvalidOffset)
        );
        assert_eq!(
            parse_title_list_args(r#"{"limit":0}"#),
            Err(TitleListArgError::InvalidLimit)
        );
        assert_eq!(
            parse_title_list_args(r#"{"limit":33}"#),
            Err(TitleListArgError::InvalidLimit)
        );
        assert_eq!(
            parse_title_list_args(r#"{"limit":"12"}"#),
            Err(TitleListArgError::InvalidLimit)
        );
    }

    #[test]
    fn streams_large_paginated_utf8_titles_with_exact_content_length() {
        let owned: std::vec::Vec<(std::string::String, std::string::String)> = (0..32)
            .map(|i| {
                let name = std::format!(
                    "PPSA{:05}_Ação 🎮_\"quoted\"_\\dir\\_{}",
                    i,
                    "x".repeat(30)
                );
                let path = std::format!("/data/homebrew/{}", name);
                (path, name)
            })
            .collect();
        let refs: std::vec::Vec<TitleEntryRef<'_>> = owned
            .iter()
            .map(|(p, n)| TitleEntryRef {
                path: p.as_str(),
                name: n.as_str(),
                has_eboot: true,
                has_param: true,
                truncated: false,
            })
            .collect();

        let mut raw = std::vec::Vec::new();
        assert!(send_title_list_page_mcp(&mut raw, "11", &refs, true, Some(32)));
        let text = core::str::from_utf8(&raw).unwrap();
        let (hdrs, body) = text.split_once("\r\n\r\n").unwrap();
        let cl = hdrs.lines().find_map(parse_content_length_header).unwrap();
        assert_eq!(cl, body.len());
        assert!(body.len() > 4096);
        assert!(body.contains("Ação 🎮"));
        assert!(body.contains(r#"\"count\":32,\"has_more\":true,\"next_offset\":32"#));
    }

    #[test]
    fn final_page_emits_false_and_null_next_offset() {
        let mut raw = std::vec::Vec::new();
        assert!(send_title_list_page_mcp(&mut raw, "12", &[], false, None));
        let text = core::str::from_utf8(&raw).unwrap();
        let (hdrs, body) = text.split_once("\r\n\r\n").unwrap();
        let cl = hdrs.lines().find_map(parse_content_length_header).unwrap();
        assert_eq!(cl, body.len());
        assert!(body.contains(r#"\"titles\":[],\"count\":0,\"has_more\":false,\"next_offset\":null"#));
    }
}
