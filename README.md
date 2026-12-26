# ps5-title-mcp

> **Native `#![no_std]` Rust PS5 On-Console Native Title (`PPSAxxxxx`), USB & ShadowMountPlus Staging MCP Server (`ps5-titled.elf`, FW 1.00–14.42).**
>
> Part of the **[PS5 MCP Suite](https://renan-marcel.github.io/ps5-mcp-suite/)** · Powered by [`renan-marcel/ps5-mcp-core`](https://github.com/renan-marcel/ps5-mcp-core) + [`renan-marcel/PS5_PayloadSDK`](https://github.com/renan-marcel/PS5_PayloadSDK).

## Features

- Runs **MCP Streamable HTTP (`2025-03-26`)** directly on the PS5 at `http://<PS5_IP>:9102/mcp` + Web UI at `http://<PS5_IP>:9102/`.
- **Zero-allocation streaming SHA-256** in pure `#![no_std]` Rust to verify `eboot.bin`, `libc.prx`, `param.json`, and `icon0.png` directly on the PS5.
- **5 MCP tools:** `ps5_title_list_installed`, `ps5_title_inspect`, `ps5_title_verify_checksums`, `ps5_title_usb_list`, `ps5_title_stage_from_usb`.

## Build

```powershell
.\build.ps1
# Outputs out\ps5-titled.elf
```

## License

[GPL-3.0-only](LICENSE.txt)
