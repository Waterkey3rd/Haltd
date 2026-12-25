### Real-time RTT terminal & signal decoding

- **RTT Terminal** — opens a native VS Code terminal attached to any active RTT up-channel (with ANSI color passthrough and optional `haltd.rtt.localEcho` for shell firmware).
- **RTT WebUI** — multi-channel cached viewer with search, level/regex filters, `.log` export, and automatic plotting for `struct:Type` and `key=value` channels.

Make sure your firmware initializes SEGGER RTT (`_SEGGER_RTT` present in the ELF) or specify `controlBlock` in `.haltd/rtt.yaml`.

[RTT Configuration Guide](https://github.com/Waterkey3rd/Haltd/blob/main/docs/usage.md)
