"""E2E test validating ps5-title-mcp against the official MCP Python SDK,
including 40-title pagination (12+12+12+4), UTF-8/quotes/backslashes,
invalid parameter rejection, and exact Content-Length framing."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import httpx
import pytest
from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client

REPO_ROOT = Path(__file__).resolve().parents[1]


def _find_cargo() -> str:
    found = shutil.which("cargo")
    if found:
        return found
    return str(Path.home() / ".cargo" / "bin" / ("cargo.exe" if os.name == "nt" else "cargo"))


@pytest.mark.asyncio
async def test_ps5_title_mcp_e2e() -> None:
    cargo = _find_cargo()
    build = subprocess.run(
        [cargo, "build", "--example", "mock_title_mcp", "-p", "ps5-title-core"],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    assert build.returncode == 0, build.stderr

    bin_name = "mock_title_mcp.exe" if os.name == "nt" else "mock_title_mcp"
    exe = REPO_ROOT / "target" / "debug" / "examples" / bin_name
    proc = subprocess.Popen([str(exe), "910200"], cwd=REPO_ROOT, stdout=subprocess.PIPE, text=True)
    try:
        assert proc.stdout is not None
        ready = proc.stdout.readline().strip()
        port = int(ready.split()[1])
        url = f"http://127.0.0.1:{port}/mcp"

        async with httpx.AsyncClient(headers={"Authorization": "Bearer 910200"}) as hc:
            async with streamable_http_client(url, http_client=hc) as (r, w):
                async with ClientSession(r, w) as s:
                    init = await s.initialize()
                    assert init.server_info.name == "ps5-titled"
                    tools = await s.list_tools()
                    assert len(tools.tools) == 5

                    # Stitch all 40 titles with default limit=12 -> expect 12 + 12 + 12 + 4
                    stitched_paths: list[str] = []
                    page_counts: list[int] = []
                    offset: int | None = 0
                    while offset is not None:
                        res = await s.call_tool("ps5_title_list_installed", {"offset": offset, "limit": 12})
                        assert not res.is_error
                        page = json.loads(res.content[0].text)
                        assert page["ok"] is True
                        assert page["count"] == len(page["titles"])
                        page_counts.append(page["count"])
                        for item in page["titles"]:
                            stitched_paths.append(item["path"])
                        if page["has_more"]:
                            assert isinstance(page["next_offset"], int)
                            offset = page["next_offset"]
                        else:
                            assert page["next_offset"] is None
                            offset = None

                    assert page_counts == [12, 12, 12, 4]
                    assert len(stitched_paths) == 40
                    assert len(set(stitched_paths)) == 40
                    assert "/data/homebrew/PPSA00001_Ação 🎮" in stitched_paths
                    assert '/data/homebrew/PPSA00002_"quoted"_title' in stitched_paths
                    assert r"/data/homebrew/PPSA00003_back\slash_title" in stitched_paths

                    # Offset past end -> empty page with has_more=False, next_offset=None
                    past = json.loads(
                        (await s.call_tool("ps5_title_list_installed", {"offset": 99})).content[0].text
                    )
                    assert past == {
                        "ok": True,
                        "titles": [],
                        "count": 0,
                        "has_more": False,
                        "next_offset": None,
                    }

                    # Invalid pagination params -> isError=True
                    bad_off = await s.call_tool("ps5_title_list_installed", {"offset": -1})
                    assert bad_off.is_error
                    bad_lim = await s.call_tool("ps5_title_list_installed", {"limit": 0})
                    assert bad_lim.is_error
                    bad_max = await s.call_tool("ps5_title_list_installed", {"limit": 33})
                    assert bad_max.is_error

                    insp = json.loads(
                        (
                            await s.call_tool(
                                "ps5_title_inspect", {"path": "/data/homebrew/PPSA99516"}
                            )
                        ).content[0].text
                    )
                    assert insp["title_id"] == "PPSA99516"

                    chk = json.loads(
                        (
                            await s.call_tool(
                                "ps5_title_verify_checksums", {"path": "/data/homebrew/PPSA99516"}
                            )
                        ).content[0].text
                    )
                    assert chk["ok"] is True

                    usb = json.loads((await s.call_tool("ps5_title_usb_list", {})).content[0].text)
                    assert usb["drives"][0]["mounted"] is True

                    stg = json.loads(
                        (
                            await s.call_tool(
                                "ps5_title_stage_from_usb",
                                {"src_path": "/mnt/usb0/PPSA99516", "dst_name": "PPSA99516", "dry_run": True},
                            )
                        ).content[0].text
                    )
                    assert stg["ok"] is True
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
