# HermNIC

<img src="assets/images/hermnic-logo.png" alt="HermNIC logo" width="260" align="right" />

Cross-platform Rust port of BindProxy (C#/Avalonia), renamed HermNIC: pin a browser's traffic to a specific network interface by running a local HTTP/CONNECT proxy whose outbound sockets are bound to that NIC's IPv4 address, then launching a Chromium-family browser pointed at it.

Workspace layout:

- `core/` — `hermnic-core`: NIC enumeration, bound HTTP/CONNECT proxy, bound DNS resolver, per-NIC session management, browser detection and launching, throughput metering, en/cs localization. Zero UI dependencies; designed so a Tauri GUI can sit on the same API later.
- `tui/` — `hermnic`: ratatui terminal UI.

## Build & run

```sh
cargo build --release
./target/release/hermnic            # system locale decides en/cs
./target/release/hermnic --lang cs  # or --lang=en
```

Requires stable Rust (tested with 1.96). Tests: `cargo test` (65 tests: the original xUnit suite ported as unit tests plus DNS/proxy/session integration tests).

## TUI keys

| Key | Action |
|---|---|
| ↑ / ↓ | select NIC |
| 1–9 | launch Nth detected browser through the selected NIC |
| u | toggle profile mode: isolated (default) ↔ user-default profile |
| m | start the proxy manually (no browser) |
| d | set a custom DNS server for the NIC (blank = NIC default) |
| s | stop the selected NIC's proxy |
| l | toggle the error log tab (c clears it there) |
| r / F5 | re-detect NICs and browsers |
| q / Ctrl+C | quit (stops all proxies) |

User-default profile mode requires the browser to be fully closed first, exactly like the C# version; the check errs toward "running" when in doubt.

## Why the proxy and browser detection are hand-rolled

Existing crates were evaluated and rejected for this use case. Forward-proxy crates are either MITM-oriented (hudsucker, rustgate — CA generation and TLS termination we explicitly don't want), CLI tools rather than libraries (http-tunnel, tun2proxy), or minimal wrappers — and none of them expose the one feature HermNIC exists for: binding each outbound socket to a chosen local IPv4, with a pluggable DNS resolver bound to the same NIC. Browser-detection crates are either unmaintained single-release experiments (`browsers` 0.1.0, 2023) or bundle detection incidentally inside a much larger windowing/CDP framework (`crowser`). Both hand-rolled pieces are small (~400 and ~150 lines), trait-mocked, and covered by the ported test suite.

## Behavior parity with the C# original

The proxy semantics are a 1:1 port, verified by the ported test suite:

- ephemeral listener on 127.0.0.1, outbound TCP bound to the NIC's IPv4 before connect (10 s connect timeout → 504; refusal → 502)
- CONNECT tunneling and absolute-URI HTTP rewritten to origin-form with `Connection: close` (one upstream connection per request), `Proxy-Connection` stripped
- request head capped at 32 KiB (431), malformed heads → 400
- hand-rolled DNS A-record client over a UDP socket bound to the NIC and `connect()`ed to the server (spoofed replies from other sources are dropped by the OS), 2 s timeout, servers tried in order, cache TTL capped at 5 min, zero TTL uncached
- `0.0.0.0` answers treated as an ad-block sinkhole: 502 without an error-log entry
- rolling 5 s throughput window, per-session error state cleared on the next successful connection, global 200-entry error log
- Chromium launch flags: `--proxy-server`, `--proxy-bypass-list=<-loopback>`, isolated `--user-data-dir` per browser+NIC, `--no-first-run --no-default-browser-check`

## Platform notes

**Windows** — browser discovery reads `StartMenuInternet` from the registry (HKLM, HKLM WOW6432Node, HKCU) as before; per-NIC DNS servers come from the OS. The Windows-specific code (`winreg`, `tasklist` running-check) is cfg-gated and compiles for the target, but this port was developed and tested on Linux — give it a smoke test on Windows.

**Linux** — two things differ from Windows by nature:

- *Browser discovery* scans known executable names (chrome, chromium, brave, msedge, vivaldi, opera) on PATH and common install dirs. If nothing is found, manual proxy start still works.
- *Egress pinning is done properly.* Linux uses a weak host model: binding a socket's **source address** does not force the packet out of that interface — the destination route decides, so on a multi-homed box traffic could silently leave via the default-route NIC. HermNIC therefore additionally sets `SO_BINDTODEVICE` with the interface name on every outbound TCP connection and DNS UDP socket. This is unprivileged since kernel 5.7 (2020); on older kernels the setsockopt fails and HermNIC silently falls back to source-address-only binding. (Windows uses a strong host send model, where the source-address bind already pins the interface — which is why the C# original never needed this.)
- *Per-interface DNS* isn't a first-class OS concept. The port filters the interface's reported servers to IPv4 and, when they're only the systemd-resolved stub (127.0.0.53), falls back through: `resolvectl dns <ifname>` per-link servers → upstream servers from `/run/systemd/resolve/resolv.conf` → any remaining non-loopback servers. If that chain comes up empty, the resolver returns "no DNS servers configured for this NIC (set a DNS override)" — the `d` key override is the designed escape hatch.

**WebRTC caveat (carried over)** — an HTTP proxy only covers TCP traffic the browser sends through it; WebRTC can still leak the real interface. Same limitation as the original.


## IPv6: full dual-stack

HermNIC is dual-stack end to end:

- **NIC model** — each NIC additionally carries its first global IPv6 address (GUA preferred, ULA accepted) when it also has an IPv6 gateway; link-local is never used. IPv4 remains the required baseline: v6-only NICs are not yet supported.
- **DNS** — when the NIC has usable IPv6, A and AAAA are queried concurrently per server; a family that times out or errors while the other succeeds is simply dropped from the candidate list, so a flaky AAAA path never breaks browsing. IPv6 DNS servers (from RA/DHCPv6 or resolvectl) are used with a v6-bound socket; without a v6 source they're skipped. Both v4 and v6 IP literals pass through, and the DNS override accepts either family.
- **Connect** — the resolver returns an ordered candidate list (v6 first). The proxy tries candidates in order under one shared connect budget: a broken family fails fast (unreachable/unsupported) and falls through to the next candidate, so total wait never exceeds the 10 s timeout. Each socket is family-matched, source-bound (v4/v6 respectively) and device-pinned on Linux.
- **CONNECT/HTTP parsing** — `CONNECT [2001:db8::1]:443` and `http://[v6]:port/` URIs are accepted; the bare literal is passed to the resolver.
- **Sinkholes** — ad-block DNS answers of `0.0.0.0` *and* `::` are filtered; if nothing else remains the client gets the usual "blocked by DNS" 502 with no error-log noise.

The development sandbox has no IPv6 stack, so v6 *sockets* couldn't be exercised end-to-end here — the fallback path could (and is tested: a dead v6 candidate falls through to v4). Give the happy path a try on your dual-stack network: `curl -6` through the proxy is the quickest check.

## Tauri GUI (phase 2)

The core exposes everything a GUI needs without polling internals: `SessionManager::subscribe()` and `ProxySession::subscribe()` are `tokio::sync::watch` counters that tick on any observable change (connections, throughput samples, errors, DNS override, launched PIDs), and the error log has its own counter. A Tauri backend can hold the `SessionManager`, forward those watch changes as events to the webview, and call the same `get_or_start` / `stop` / `set_dns_override` / `launch` API the TUI uses.
