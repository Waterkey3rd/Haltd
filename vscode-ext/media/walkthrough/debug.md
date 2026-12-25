### Debug, Live Watch & Timeline

Press **F5** to flash changed sectors and stop at `main`, or pick **Haltd: Attach** to inspect a running board without resetting.

- **Live Watch** — monitor globals, structs, and C++ containers (`std::array`, `Eigen`, `etl`) while the CPU runs. Place the cursor on any symbol and press `Ctrl+W` (`Cmd+W` on macOS).
- **Timeline** — stream 1 kHz HSS or polled waveforms directly in an oscilloscope panel (`Ctrl+G` to add the symbol under the cursor, `Ctrl+Shift+T` to open).
- **Build & Reload** — press `F6` to rebuild, flash changed sectors, and keep watches intact.

[WebUI & Timeline Guide](https://github.com/Waterkey3rd/Haltd/blob/main/docs/webui.md)
