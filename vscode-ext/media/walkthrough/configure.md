### One-step project configuration

**Configure Project** scans your workspace (`*.ioc`, `CMakeLists.txt`, `Makefile`, `*_FLASH.ld`, and built ARM `.elf` files) to generate:

- `.haltd/project.yaml` — team-shared target device, ELF path, SWD speed, and safety settings.
- `.vscode/launch.json` — thin `Haltd: Build & Debug` and `Haltd: Attach` entries that inherit from `.haltd/project.yaml`.
- Cached CMSIS-SVD file for the Peripherals view.

Your personal probe serial or DLL path stays isolated in `.haltd/local.yaml` (auto-gitignored).

[Project Configuration Reference](https://github.com/Waterkey3rd/Haltd/blob/main/docs/usage.md)
