### 一键配置固件工程

**一键配置工程** 会扫描当前工作区（`*.ioc`、`CMakeLists.txt`、`Makefile`、`*_FLASH.ld` 以及已编译的 ARM `.elf`），自动生成：

- `.haltd/project.yaml` — 团队共享的目标芯片、ELF 路径、SWD 速率与安全配置。
- `.vscode/launch.json` — 极简的 `Haltd: Build & Debug` 与 `Haltd: Attach` 入口，默认继承 `.haltd/project.yaml`。
- 缓存对应的 CMSIS-SVD 文件，供外设寄存器视图使用。

个人探针序列号或 DLL 路径隔离保存在 `.haltd/local.yaml`（已自动加入 `.gitignore`）。

[工程配置说明](https://github.com/Waterkey3rd/Haltd/blob/main/docs/usage.md)
