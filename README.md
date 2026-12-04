# WSL Desktop

WSL Desktop 是面向 Windows 11 的 WSL 可视化管理工具，使用 Rust 和 Slint 构建。你可以从一个窗口管理 Linux 发行版、磁盘、备份和任务记录。

## 功能

| 模块 | 可以做什么 |
| --- | --- |
| 发行版 | 查看 WSL 版本、运行状态、注册目录和可读取的 VHDX 文件大小。启动、停止、重启，打开终端、Linux 文件或 VS Code。 |
| 发行版目录 | 浏览 WSL 官方在线目录，选择安装位置，查看安装进度和任务结果。 |
| 资源与磁盘 | 配置当前 Windows 用户下所有 WSL 2 实例共享的 CPU、内存和交换空间。移动、扩容、克隆，以及将 WSL 1 搬迁到新实例。 |
| 备份与还原 | 导出 TAR 或流式压缩的 TAR.GZ，从归档还原到新名称和新目录。 |
| 任务中心 | 排队执行管理任务、查看结果、在受支持阶段取消操作，以及核对中断后可能已经生效的结果。 |
| 网络与 SSH | 测试直连、系统代理或自定义代理，编辑 WSL 2 自动代理设置，查询和切换已安装的 Linux SSH 服务。 |
| 设置与日志 | 跟随系统、浅色和深色主题，中英日界面，日志分页、轮转和清理。 |
| Hermes 与本地 MCP | 管理专用 Hermes WSL 2 实例及本机配置面板。MCP 默认仅列出发行版，可显式授权指定实例的启停。 |

## 运行条件

- Windows 11，已安装并启用 WSL。可在 Windows 终端运行 `wsl -l -v` 查看状态。
- 移动、扩容和指定目录安装依赖本机 WSL 版本支持相应命令。
- 从 [GitHub Releases](https://github.com/Laivikto/WSL-Desktop/releases/latest) 下载 Windows x64 版 WSL-Desktop.exe，放入可写目录后双击运行。
- 程序优先把设置和日志写在 EXE 同级目录。目录不可写时改用本机临时目录，设置页会显示路径。发行版及其数据仍由 WSL 管理。

若应用显示 `Wsl/E_ACCESSDENIED`，先在普通 Windows 终端运行 `wsl -l -v`。如果终端有结果，尝试从同一终端或资源管理器直接打开用户目录下的 EXE。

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

- **备份和还原**：先停止源实例，再选择支持硬链接的目标卷，例如 NTFS，保存为 `.tar` 或 `.tar.gz`。还原时使用新名称和未创建的目标目录。压缩归档还原目前会先解压为临时 TAR，需要预留空间。
- **在线安装取消**：如果 WSL 已接手注册，取消后任务可能进入「待核对」。请先查看发行版列表和目标目录，再决定是否重试。
- **资源设置**：CPU、内存、交换空间和自动代理写入当前 Windows 用户的 `.wslconfig`，通常在所有 WSL 实例停止后重新启动时生效。应用连接测试中的代理设置与 WSL 自己的下载行为各自生效。
- **SSH**：需要目标发行版已运行，并已启用 systemd、安装 OpenSSH Server。应用可以查询服务和启停，远程是否可达取决于 WSL 网络和防火墙设置。
- **Hermes**：在「资源与备份 → Hermes Agent」用可信来源的 Linux rootfs TAR 创建 `Hermes-Agent`，或使用已注册的同名 WSL 2 实例。安装需要 `curl`、`bash` 和 `flock`。Ubuntu 24.04 实测还需要 `libatomic1`。安装后可检测版本，打开仅监听本机的配置面板。模型登录和密钥在面板里配置。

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

默认只提供 `wsl_list`。需要启停时可显式追加 `--allow-lifecycle` 和目标发行版名称。该模式会把读取与启停范围限定到该实例。调用记录写入本地日志目录。

## 验证状态

本机已验证 Windows x64 构建、WSL 发行版读取，以及独立 WSL 2 实例中的 Hermes 安装和本机面板 HTTP 响应。Hermes 面板按钮到真实模型回复、ARM64、只读 U 盘、跨盘迁移和大文件中断恢复仍待完整实机验收。部分后台提示仍在补齐英日文。

提交问题时请附上 Windows 版本、`wsl --version`、复现步骤和已去除个人路径、凭据的相关日志。
