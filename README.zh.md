# WSL Desktop

[English](README.md) · 简体中文 · [下载 Windows 版](https://github.com/Laivikto/WSL-Desktop/releases/latest)

WSL Desktop 是面向 Windows 11 的 WSL 可视化管理工具，使用 Rust 和 Slint 构建。你可以从一个窗口管理 Linux 发行版、磁盘、备份和任务记录。

## 下载与首次运行

1. 在 Windows 11 x64 上打开 [最新版本](https://github.com/Laivikto/WSL-Desktop/releases/latest)，展开 **Assets**，下载 `WSL-Desktop.exe`。
2. 把 EXE 放进自己的可写文件夹，双击打开。程序优先将设置和日志保存在这个文件夹，目录不可写时改用 %LOCALAPPDATA%\WSL-Desktop，仅在该位置也不可用时使用临时目录。实际路径可在「设置」中查看。
3. 打开「我的发行版」，点击「刷新」。在 Windows 终端运行 `wsl -l -v`，可核对发行版名称、运行状态和 WSL 版本。

如果应用显示「状态未知」，说明它已读取发行版登记信息，但未能获取实时状态。可在「设置」中查看日志。若日志出现 `Wsl/E_ACCESSDENIED`，而终端能列出发行版，可关闭应用，从同一个终端运行 EXE，再次刷新。

## 功能

| 模块 | 可以做什么 |
| --- | --- |
| 发行版 | 查看 WSL 版本、运行状态、注册目录和可读取的 VHDX 文件大小。启动、停止、重启，打开终端、Linux 文件或 VS Code 及兼容编辑器（Cursor、Windsurf、VSCodium、Antigravity）。 |
| 发行版目录 | 浏览 WSL 官方在线目录，选择安装位置，查看安装进度和任务结果。 |
| 资源与磁盘 | 配置当前 Windows 账户下 WSL 2 实例共享的 CPU、内存、交换空间以及高级选项（`networkingMode`、`dnsTunneling`、`firewall`、`autoMemoryReclaim`、`sparseVhd`）。支持移动、扩容、VHDX 空间回收（`fstrim` + 稀疏压缩）、克隆及 WSL 1 搬迁。 |
| 备份与还原 | 导出 TAR 或流式压缩的 TAR.GZ，从归档还原到新名称和新目录。 |
| 任务中心 | 排队执行管理任务、查看结果、在受支持阶段取消操作，以及核对中断后可能已经生效的结果。 |
| 网络与 SSH | 测试直连、系统代理或自定义代理，编辑 WSL 2 自动代理设置，查询和切换已安装的 Linux SSH 服务。 |
| 设置与日志 | 跟随系统、浅色和深色主题，中英日界面，日志分页、轮转和清理。 |
| Hermes 与本地 MCP | 管理专用 Hermes WSL 2 实例及本机配置面板。MCP 默认提供只读诊断工具（`wsl_list`、`wsl_environment`、`wsl_disk_info`、`wsl_config`），可显式授权指定实例的启停。 |

## 运行条件

- Windows 11，已安装并启用 WSL。可在 Windows 终端运行 `wsl -l -v` 查看状态。
- 移动、扩容和指定目录安装依赖本机 WSL 版本支持相应命令。

## 从源码构建

需要 **Rust 1.93 或更新版本**和与目标匹配的 Windows 工具链。MSVC 目标需要 Visual Studio Build Tools 的 C++ 工具集和 Windows SDK。GNU 目标需要 MinGW-w64 链接器及 `windres`。

在仓库根目录运行：

```powershell
cargo test --workspace --locked
cargo build --release --locked
.\target\release\wsl-desktop.exe
```

应用和 UI 位于 `crates/wsl-app`，WSL 命令、磁盘及归档处理位于 `crates/wsl-core`。

## 操作说明

- **备份和还原**：先停止源实例，再选择目标目录，保存为 `.tar` 或 `.tar.gz`。还原时使用新名称和未创建的目标目录。WSL 直接导入压缩归档。程序按压缩文件大小的三倍预检可用空间，实际占用可能更高。扩容会在确认全部发行版停止后执行 wsl --shutdown。
- **在线安装取消**：如果 WSL 已接手注册，取消后任务可能进入「待核对」。请先查看发行版列表和目标目录，再决定是否重试。
- **资源设置**：CPU、内存、交换空间和自动代理写入当前 Windows 用户的 `.wslconfig`，通常在所有 WSL 实例停止后重新启动时生效。应用连接测试中的代理设置与 WSL 自己的下载行为各自生效。
- **SSH**：需要目标发行版已运行，并已启用 systemd、安装 OpenSSH Server。应用可以查询服务和启停，远程是否可达取决于 WSL 网络和防火墙设置。
- **Hermes**：在「资源与备份 → Hermes Agent」用可信来源的 Linux rootfs TAR 创建 `Hermes-Agent`，或使用已注册的同名 WSL 2 实例。安装需要 `curl`、`bash`、`flock` 和 `sha256sum`。Hermes 可使用直连、Windows 为安装脚本解析的代理或无认证自定义代理。带认证的代理仅用于连接测试。WSL 2 NAT 下的回环地址指向 Linux，请使用 WSL 可访问的代理地址。Ubuntu 24.04 实测还需要 `libatomic1`。安装后可检测版本，打开仅监听本机的配置面板。模型登录和密钥在面板里配置。

## 本地 MCP

将以下配置添加到支持本地 stdio MCP 服务的客户端，把路径改成实际的 EXE 路径。

```json
{
  "mcpServers": {
    "wsl-desktop": {
      "command": "C:\\Tools\\WSL-Desktop\\WSL-Desktop.exe",
      "args": ["--mcp"]
    }
  }
}
```

默认提供只读工具：`wsl_list`、`wsl_environment`、`wsl_disk_info` 和 `wsl_config`。需要启停时可显式追加 `--allow-lifecycle` 和目标发行版名称。该模式会把读取、磁盘诊断与启停范围限定到该实例。调用记录写入本地日志目录。

## 验证状态

Windows x64 的 GitHub Actions CI 在每次推送时自动执行翻译检查、全仓单元测试、`clippy -D warnings` 和 Release 构建。本机已验证 Windows x64 构建、WSL 发行版读取，以及独立 WSL 2 实例中的 Hermes 安装和本机面板 HTTP 响应。Hermes 面板按钮到真实模型回复、ARM64、只读 U 盘、跨盘迁移和大文件中断恢复仍待完整实机验收。

提交问题时请附上 Windows 版本、`wsl --version`、复现步骤和已去除个人路径、凭据的相关日志。
