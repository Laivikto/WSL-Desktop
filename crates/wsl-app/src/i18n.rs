//! Runtime translation for messages produced on the Rust side.
//!
//! The interface text lives in `main.slint` and is translated by Slint's own
//! `@tr()` mechanism. Messages raised in Rust - backend failures, task stages,
//! progress hints - never pass through that path, so they are localised here
//! instead.
//!
//! Each message has a stable identifier and one template per supported
//! language. Placeholders use `{name}` syntax and are substituted by `t()`, which
//! keeps call sites readable and avoids the `format!` argument-order traps.

use std::sync::atomic::{AtomicU8, Ordering};

/// 0 = 简体中文 (the source language), 1 = English, 2 = 日本語.
static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Record the active language. Values outside 0..=2 fall back to Chinese.
pub fn set_language(index: i32) {
    let value = match index {
        1 => 1,
        2 => 2,
        _ => 0,
    };
    CURRENT.store(value, Ordering::Release);
}

pub fn language_index() -> u8 {
    CURRENT.load(Ordering::Acquire)
}

/// Render `id` in the active language, substituting `{key}` placeholders.
///
/// An unknown id returns the id itself, so a missing entry shows up on screen
/// instead of silently disappearing.
pub fn t(id: &str, args: &[(&str, &str)]) -> String {
    render(language_index(), id, args)
}

/// Render `id` in an explicit language. Pure, so tests need not touch the
/// process-wide language setting.
pub fn render(language: u8, id: &str, args: &[(&str, &str)]) -> String {
    let Some((zh, en, ja)) = lookup(id) else {
        return id.to_owned();
    };
    let template = match language {
        1 => en,
        2 => ja,
        _ => zh,
    };
    if args.is_empty() {
        return template.to_owned();
    }
    let mut text = template.to_owned();
    for (key, value) in args {
        text = text.replace(&format!("{{{key}}}"), value);
    }
    text
}


const TASK_KINDS: &[&str] = &[
    "kind.move", "kind.resize", "kind.backup", "kind.restore", "kind.hermes_env",
    "kind.clone", "kind.migrate", "kind.install", "kind.hermes_install", "kind.compact",
    "kind.compact_sparse",
];

pub fn task_subject(subject: &str) -> String {
    let translated = t("task.default_location", &[]);
    for marker in ["WSL 默认位置", "WSL default location", "WSL 既定の場所"] {
        if let Some(prefix) = subject.strip_suffix(marker) {
            return format!("{prefix}{translated}");
        }
    }
    subject.to_owned()
}

/// Older journal entries stored the title in the language active at creation.
pub fn task_title(title: &str) -> String {
    TASK_KINDS.iter().find_map(|id| {
        let (zh, en, ja) = lookup(id)?;
        [zh, en, ja].contains(&title).then(|| t(id, &[]))
    }).unwrap_or_else(|| title.to_owned())
}

const MESSAGES: &[(&str, &str, &str)] = &[
    ("请先完成或移除涉及该发行版的队列任务。", "Finish or remove queued tasks for this distribution first.", "このディストリビューションの待機タスクを完了または削除してください。"),
    ("请先启动发行版。", "Start the distribution first.", "先にディストリビューションを起動してください。"),
    ("发行版须启用 systemd 并安装 OpenSSH Server。", "Enable systemd and install OpenSSH Server in the distribution.", "systemd を有効にし、OpenSSH Server をインストールしてください。"),
    ("未知的 SSH 操作。", "Unknown SSH operation.", "不明な SSH 操作です。"),
    ("发行版名称无效。", "Invalid distribution name.", "ディストリビューション名が無効です。"),
    ("用户名只能包含字母、数字、下划线、连字符和点。", "Use only letters, digits, underscores, hyphens and dots in usernames.", "ユーザー名には英数字、下線、ハイフン、ピリオドのみ使用できます。"),
    ("写入后未能从 /etc/wsl.conf 读到默认用户。", "Could not read the default user back from /etc/wsl.conf.", "保存後に /etc/wsl.conf から既定のユーザーを取得できませんでした。"),
    ("路径包含不支持的字符或上级目录。", "The path contains unsupported characters or a parent directory reference.", "パスに未対応の文字か親ディレクトリの指定があります。"),
    ("已有任务在执行，这项操作已进入等待队列。", "A task is running. This operation was queued.", "実行中のタスクがあるため、操作をキューに追加しました。"),
    ("已有任务在执行，请等当前任务结束再操作。", "Wait for the current task to finish.", "現在のタスクが終了するまでお待ちください。"),
    ("配置面板已停止。", "Dashboard stopped.", "パネルを停止しました。"),
    ("无法访问配置面板会话。", "Cannot access the dashboard session.", "パネルのセッションにアクセスできません。"),
    ("配置面板暂未响应，请稍后重试或停止面板后重新打开。", "Dashboard not responding. Retry later or stop and reopen it.", "パネルが応答しません。後で再試行するか、停止して開き直してください。"),
    ("CPU 数量须为 1–1024 的整数。", "CPU count must be an integer from 1 to 1024.", "CPU 数は 1～1024 の整数で指定してください。"),
    ("为保护凭据，Hermes 安装不传递代理账号或密码。请使用无认证代理或直连。", "Hermes will not forward proxy credentials. Use a proxy without authentication or a direct connection.", "Hermes はプロキシ認証情報を転送しません。認証不要のプロキシまたは直接接続を使用してください。"),
    ("无法解析 Windows 系统代理。", "Could not resolve the Windows proxy.", "Windows のプロキシを取得できません。"),
    ("请输入 http://、https:// 或 socks5:// 地址。", "Enter an http://, https:// or socks5:// address.", "http://、https:// または socks5:// のアドレスを入力してください。"),
    ("不支持此代理地址格式。", "Unsupported proxy address format.", "未対応のプロキシアドレス形式です。"),
    ("代理地址需要明确指定端口。", "Specify the proxy port.", "プロキシのポートを指定してください。"),
    ("代理端口须为 1–65535。", "Use a proxy port from 1 to 65535.", "プロキシポートは 1～65535 です。"),
    ("请输入主机名或 IP，地址内不能包含用户名、密码或路径。", "Enter a host or IP without credentials or a path.", "認証情報やパスを含まないホスト名または IP を指定してください。"),
    ("代理凭据格式无效。请填写账号，账号不可含冒号，凭据不可含控制字符。", "Enter a username without colons. Credentials cannot contain control characters.", "ユーザー名にコロンは使用できません。認証情報に制御文字は使えません。"),
    ("代理拒绝认证。请核对账号、密码和代理的认证方式。", "Proxy authentication failed. Check credentials and authentication method.", "プロキシ認証に失敗しました。認証情報と認証方式を確認してください。"),
    ("代理拒绝认证。请核对账号和密码。", "Check your proxy credentials.", "プロキシ認証情報を確認してください。"),
    ("无法解析服务器或代理地址。", "Could not resolve the server or proxy.", "サーバーまたはプロキシの名前解決に失敗しました。"),
    ("无法连接，请检查主机和端口。", "Could not connect. Check host and port.", "接続できません。ホストとポートを確認してください。"),
    ("连接超时。", "Connection timed out.", "接続がタイムアウトしました。"),
    ("连接测试超时，请检查网络或代理是否响应。", "Connection test timed out. Check the network and proxy.", "接続テストがタイムアウトしました。ネットワークとプロキシを確認してください。"),
    ("HTTPS 验证失败，请检查系统证书和代理配置。", "HTTPS validation failed. Check certificates and proxy settings.", "HTTPS 検証に失敗しました。証明書とプロキシ設定を確認してください。"),
    ("未收到有效 HTTP 响应，请检查网络和代理。", "No valid HTTP response. Check the network and proxy.", "有効な HTTP 応答がありません。ネットワークとプロキシを確認してください。"),
    ("请输入完整的 HTTP 或 HTTPS 测试地址。", "Enter a full HTTP or HTTPS test URL.", "完全な HTTP または HTTPS テスト URL を入力してください。"),
    ("测试地址须为 HTTP 或 HTTPS，且不能包含凭据或片段。", "Use an HTTP or HTTPS URL without credentials or fragments.", "認証情報やフラグメントのない HTTP または HTTPS URL を指定してください。"),
    ("代理绕过名单太长。", "Proxy bypass list is too long.", "プロキシ除外リストが長すぎます。"),
    ("绕过名单中的网段格式无效，例如 10.0.0.0/8。", "Invalid network range. Example 10.0.0.0/8.", "ネットワーク範囲が無効です。例 10.0.0.0/8。"),
    ("绕过名单请使用域名、IP、网段或单独的 *，条目之间用逗号分隔。", "Use comma-separated domains, IPs or networks, or * alone.", "ドメイン、IP、ネットワークをカンマで区切るか、* のみを指定してください。"),
    ("专用实例已就绪，可以安装 Hermes。", "The dedicated distribution is ready for Hermes.", "専用環境に Hermes をインストールできます。"),
    ("还没有 Hermes 专用实例。请先使用可信的 Linux TAR 创建 Hermes-Agent。", "Create Hermes-Agent from a trusted Linux TAR first.", "信頼できる Linux TAR から Hermes-Agent を作成してください。"),
    ("Hermes-Agent 须为 WSL 2 发行版。", "Hermes-Agent requires WSL 2.", "Hermes-Agent には WSL 2 が必要です。"),
    ("已打开 Hermes-Agent 专用终端。", "Opened the Hermes-Agent terminal.", "Hermes-Agent ターミナルを開きました。"),
    ("等待 Hermes 安装超时。", "Hermes installation timed out.", "Hermes のインストールがタイムアウトしました。"),
    ("WSL 未显式设置 autoProxy，当前使用宿主环境默认值。", "autoProxy uses the host default.", "autoProxy はホストの既定値を使用します。"),
    ("无法读取 Linux 主目录。", "Could not read the Linux home directory.", "Linux ホームディレクトリを取得できません。"),
    ("已有任务正在运行，请完成后重试。", "A task is running. Try again when it finishes.", "タスクの完了後に再試行してください。"),
    ("请输入有效容量（如 1.5 GiB 或 1536 MB），只有交换空间允许填写 0。", "Enter a valid size such as 1.5 GiB or 1536 MB. Only swap can be zero.", "1.5 GiB や 1536 MB などの容量を入力してください。0 はスワップのみ指定できます。"),
    ("请输入大于 0 的有效磁盘容量（如 64 GiB、256GB 或 1TB）。", "Enter a valid disk size greater than 0 (such as 64 GiB, 256GB, or 1TB).", "0 より大きい有効なディスク容量（64 GiB、256GB、1TB など）を入力してください。"),
    ("请至少填写一项资源设置。", "Enter at least one resource setting.", "リソース設定を少なくとも 1 つ入力してください。"),
    ("请至少选择一项 WSL 2 高级配置。", "Select at least one WSL 2 advanced setting.", "WSL 2 詳細設定を少なくとも 1 つ選択してください。"),
    ("未在常用安装路径找到受支持的编辑器（VS Code、Cursor、Windsurf、VSCodium 或 Antigravity）。请手动指定编辑器路径。", "No supported editor (VS Code, Cursor, Windsurf, VSCodium, or Antigravity) was found. Specify the editor path manually.", "対応エディター（VS Code、Cursor、Windsurf、VSCodium、Antigravity）が見つかりません。実行ファイルのパスを指定してください。"),
    ("请选择受支持的编辑器可执行文件（VS Code、Cursor、Windsurf、VSCodium 或 Antigravity）。", "Choose a supported editor executable (VS Code, Cursor, Windsurf, VSCodium, or Antigravity).", "対応しているエディターの実行ファイル（VS Code、Cursor、Windsurf、VSCodium、Antigravity）を選択してください。"),
    ("空间回收需要 WSL 2 发行版。", "Space reclaim requires a WSL 2 distribution.", "領域の解放には WSL 2 ディストリビューションが必要です。"),
    ("找不到该发行版的 VHDX 磁盘文件。", "Could not find the VHDX disk file for this distribution.", "このディストリビューションの VHDX ディスクファイルが見つかりません。"),
    ("发行版尚未确认停止，无法执行空间回收。", "The distribution did not stop in time to reclaim space.", "ディストリビューションの停止を確認できなかったため、領域を解放できません。"),
    ("发行版内未安装 fstrim，请先安装 util-linux（例如 sudo apt install util-linux）。", "fstrim is not installed in the distribution. Install util-linux first (for example: sudo apt install util-linux).", "ディストリビューション内に fstrim がありません。先に util-linux をインストールしてください（例: sudo apt install util-linux）。"),
    ("已取消管理员授权，离线压缩未执行。", "Administrator approval was cancelled. Offline compaction did not run.", "管理者権限の承認がキャンセルされたため、オフライン圧縮は実行されませんでした。"),
    ("离线压缩 VHDX 仅支持 Windows。", "Offline VHDX compaction is supported on Windows only.", "VHDX のオフライン圧縮は Windows のみ対応しています。"),
    ("VHDX 路径包含无法安全传递给压缩工具的字符。", "The VHDX path contains characters that cannot be passed safely to the compaction tool.", "VHDX パスに圧縮ツールへ安全に渡せない文字が含まれています。"),
    ("未能获取离线压缩进程句柄。", "Could not acquire the offline compaction process handle.", "オフライン圧縮プロセスのハンドルを取得できませんでした。"),
    ("等待离线压缩 VHDX 完成超时。", "Timed out waiting for offline VHDX compaction to finish.", "オフライン VHDX 圧縮の完了待ちがタイムアウトしました。"),
    ("无法读取离线压缩进程退出状态。", "Could not read the exit status of offline VHDX compaction.", "オフライン VHDX 圧縮プロセスの終了コードを読み取れません。"),
    ("任务已取消，已中断当前操作。", "Task cancelled and aborted the current operation.", "タスクをキャンセルし、現在の操作を中断しました。"),
    ("正在停止发行版并启用稀疏 VHDX", "Stopping the distribution and enabling sparse VHDX", "ディストリビューションを停止し、スパース VHDX を有効にしています"),
    ("正在停止发行版以准备离线压缩 VHDX", "Stopping the distribution before offline VHDX compaction", "オフライン VHDX 圧縮のためディストリビューションを停止しています"),
    ("正在离线压缩虚拟磁盘（VHDX）", "Compacting virtual disk (VHDX) offline", "仮想ディスク（VHDX）をオフラインで圧縮しています"),
    ("正在停止发行版并核对磁盘占用", "Stopping the distribution and verifying disk usage", "ディストリビューションを停止してディスク使用量を確認しています"),
    ("正在发行版内释放未使用的数据块（fstrim）", "Releasing unused blocks inside the distribution (fstrim)", "ディストリビューション内の未使用ブロックを解放しています（fstrim）"),
    // Historical compatibility for tasks.json entries written by v0.3.7.
    ("正在停止发行版并启用稀疏 VHDX 回收空间", "Stopping the distribution and enabling sparse VHDX reclaim", "ディストリビューションを停止し、スパース VHDX による領域解放を実行しています"),
    ("无法确认源发行版的 WSL 版本。", "Could not determine the source distribution's WSL version.", "移行元のディストリビューションの WSL バージョンを確認できませんでした。"),
    ("请输入完整的绝对路径。", "Enter an absolute path.", "絶対パスを入力してください。"),
    ("请输入有效的新发行版名称，WSL 版本只接受 1 或 2。", "Enter a valid new distribution name and select WSL 1 or 2.", "有効な新しいディストリビューション名を入力し、WSL 1 または 2 を選択してください。"),
    ("该发行版名称已存在。请换一个新名称，原实例将保留。", "That distribution name is already in use. Choose a new name to keep the existing instance.", "そのディストリビューション名は使用済みです。既存のインスタンスを保持するため、別の名前を選んでください。"),
    ("找不到指定的备份文件。", "The selected backup file could not be found.", "指定されたバックアップファイルが見つかりません。"),
    ("文件名为 .tar.gz，但内容不是 Gzip。", "The file has a .tar.gz extension, but its contents are not gzip.", "拡張子は .tar.gz ですが、内容が gzip 形式ではありません。"),
    ("备份文件为空。", "The backup file is empty.", "バックアップファイルが空です。"),
    ("目标须是尚不存在的目录，且上一级目录已存在。", "Choose a new target directory inside an existing parent directory.", "既存の親フォルダーの下に新しい保存先を指定してください。"),
    ("源发行版已启动或状态不明确，请停止后重试。", "Stop the source distribution and retry once its state is confirmed.", "元のディストリビューションを停止し、状態を確認してから再試行してください。"),
    ("源磁盘文件缺少有效的 VHDX 签名。", "The source disk file has no valid VHDX signature.", "移行元のディスクファイルに有効な VHDX シグネチャがありません。"),
    ("任务已取消，尚未启动 WSL 安装。", "Installation cancelled before WSL was started.", "WSL の起動前にインストールをキャンセルしました。"),
    ("已请求停止安装，暂时无法确认 WSL 是否已完成注册。请在任务中心核对。",
        "Installation cancellation was requested. Check the Task Center to verify whether WSL finished registering the distribution.",
        "インストールの停止を要求しました。WSL で登録が完了したかタスクセンターで確認してください。"),
    ("未找到 wsl.exe。请在 Windows 终端运行 wsl --status 检查 WSL 安装情况。",
        "wsl.exe was not found. Run wsl --status in Windows Terminal to check the installation.",
        "wsl.exe が見つかりません。Windows Terminal で wsl --status を実行してインストール状況を確認してください。"),
    ("系统尚未安装 WSL。请在 Windows 终端运行 wsl --status 核对。",
        "WSL is not installed. Run wsl --status in Windows Terminal to check.",
        "WSL がインストールされていません。Windows Terminal で wsl --status を実行して確認してください。"),
    ("Windows 的 WSL 可选组件尚未启用。请在「启用或关闭 Windows 功能」中检查「适用于 Linux 的 Windows 子系统」。",
        "The WSL optional component is disabled. Check Windows Subsystem for Linux in Windows Features.",
        "WSL のオプション コンポーネントが無効です。Windows の機能で「Linux 用 Windows サブシステム」を確認してください。"),
    ("等待 WSL 响应超时。", "Timed out waiting for WSL.", "WSL からの応答がタイムアウトしました。"),
    ("请选择一个已存在的日志目录。", "Choose an existing log folder.", "既存のログフォルダーを選択してください。"),
    ("保留天数须为 1–365 的整数。", "Enter a retention period of 1–365 days.", "保存期間は 1～365 日で入力してください。"),
    ("清理周期须为 1–90 天。", "Enter a cleanup interval of 1–90 days.", "クリーンアップ間隔は 1～90 日で入力してください。"),
    ("单文件上限须为 1–1024 MiB 的整数。", "Enter a file size limit of 1–1024 MiB.", "ファイルサイズの上限は 1～1024 MiB の整数で入力してください。"),
    ("日志级别须为 error、warn、info 或 debug。", "Choose error, warn, info, or debug.", "error、warn、info、debug のいずれかを選択してください。"),
    ("正在移动发行版，由 WSL 管理磁盘文件",
        "Moving the distribution and its disk files through WSL",
        "WSL でディストリビューションとディスクファイルを移動しています"),
    ("正在扩展虚拟磁盘，由 WSL 调整文件系统",
        "Expanding the virtual disk and file system through WSL",
        "WSL で仮想ディスクとファイルシステムを拡張しています"),
    ("正在提交备份文件",
        "Finalizing the backup file",
        "バックアップファイルを確定しています"),
    ("正在检查 WSL 和虚拟磁盘是否支持快速克隆",
        "Checking WSL and disk support for fast cloning",
        "WSL と仮想ディスクが高速クローンに対応しているか確認しています"),
    ("正在导出克隆源，源发行版会保留",
        "Exporting the source distribution for cloning",
        "クローン元のディストリビューションをエクスポートしています"),
    ("正在导出 WSL 1，原实例会保留",
        "Exporting the WSL 1 distribution for migration",
        "移行元の WSL 1 ディストリビューションをエクスポートしています"),
    ("正在提交克隆磁盘，随后由 WSL 注册",
        "Finalizing the cloned disk before WSL registration",
        "WSL での登録に向けてクローンディスクを確定しています"),
    ("正在核对新发行版和磁盘位置",
        "Verifying the new distribution and its disk location",
        "新しいディストリビューションとディスクの場所を確認しています"),
    ("正在读取备份格式",
        "Checking the backup format",
        "バックアップ形式を確認しています"),
    ("WSL 正在导入并注册发行版",
        "WSL is importing and registering the distribution",
        "WSL がディストリビューションをインポートして登録しています"),
    ("正在核对新发行版的注册信息",
        "Verifying the new distribution’s registration",
        "新しいディストリビューションの登録情報を確認しています"),
    ("正在专用实例中安装 Hermes，可能需要几分钟",
        "Installing Hermes in its dedicated instance. This may take a few minutes.",
        "専用インスタンスに Hermes をインストールしています。数分かかることがあります。"),
    ("WSL 正在导出发行版",
        "WSL is exporting the distribution",
        "WSL がディストリビューションをエクスポートしています"),
    ("WSL 正在流式导出并压缩",
        "Exporting and compressing the WSL stream",
        "WSL のエクスポートをストリーミング圧縮しています"),
    ("正在复制 VHDX 磁盘",
        "Copying the VHDX disk",
        "VHDX ディスクをコピーしています"),
    ("WSL 正在下载并注册发行版",
        "WSL is downloading and registering the distribution",
        "WSL がディストリビューションをダウンロードして登録しています"),
    ("正在核对任务结果…",
        "Checking the task result…",
        "タスクの結果を確認しています…"),
    ("正在与 WSL 通信…",
        "Communicating with WSL…",
        "WSL と通信しています…"),
    ("当前启动环境无法访问 WSL。请从资源管理器直接打开 WSL Desktop，或在 Windows 终端运行 wsl -l -v 核对。",
        "This launch environment cannot access WSL. Open WSL Desktop from File Explorer or run wsl -l -v in Windows Terminal to check.",
        "現在の起動環境から WSL にアクセスできません。エクスプローラーから WSL Desktop を開くか、Windows Terminal で wsl -l -v を実行して確認してください。"),
    ("正在显示本机登记的发行版，实时状态不可用。",
        "Showing registered distributions. Live status is unavailable.",
        "登録済みのディストリビューションを表示しています。現在の状態は取得できません。"),
    ("正在显示上次查询的发行版，实时状态不可用。",
        "Showing the last distribution list. Live status is unavailable.",
        "前回取得したディストリビューション一覧を表示しています。現在の状態は取得できません。"),
    ("任务已取消，未提交输出文件。",
        "Task cancelled before saving the output file.",
        "タスクがキャンセルされ、出力ファイルは保存されませんでした。"),
    ("移动需要已停止的 WSL 2 发行版。",
        "Stop the WSL 2 distribution before moving it.",
        "移動する前に WSL 2 ディストリビューションを停止してください。"),
    ("扩容前请先关闭全部 WSL 发行版。所选发行版须为 WSL 2。",
        "Stop all WSL distributions before expanding the disk. The selected distribution must use WSL 2.",
        "拡張の前にすべての WSL ディストリビューションを停止してください。対象は WSL 2 である必要があります。"),
    ("虚拟磁盘扩容命令已完成。",
        "The virtual disk expansion command has completed.",
        "仮想ディスクの拡張コマンドが完了しました。"),
    ("为获得一致的备份，请先停止该发行版。",
        "Stop the distribution to create a consistent backup.",
        "一貫性のあるバックアップを作成するため、ディストリビューションを停止してください。"),
    ("备份文件已存在，请换个文件名。",
        "The backup file already exists. Choose a different name.",
        "バックアップファイルが既に存在します。別の名前を選んでください。"),
    ("请先停止要克隆的发行版。",
        "Stop the source distribution before cloning it.",
        "クローン元のディストリビューションを停止してください。"),
    ("此入口只搬迁已停止的 WSL 1 发行版。",
        "Stop the WSL 1 distribution before migrating it.",
        "移行する前に WSL 1 ディストリビューションを停止してください。"),
    ("已回收本任务创建的临时归档。",
        "Reclaimed this task’s temporary archive.",
        "このタスクの一時アーカイブを回収しました。"),
    ("临时归档的路径或文件身份已变化，任务已暂停。",
        "The temporary archive’s path or identity changed. The task was paused.",
        "一時アーカイブのパスまたはファイル識別情報が変わったため、タスクを一時停止しました。"),
    ("同一操作已在队列中。",
        "That operation is already queued.",
        "同じ操作は既にキューにあります。"),
    ("已保存。到「任务中心」继续队列。",
        "Task saved. Resume the queue from the Task Center.",
        "タスクを保存しました。タスクセンターでキューを再開してください。"),
    ("已移除等待任务。",
        "Removed the queued task.",
        "待機中のタスクを削除しました。"),
    ("安装命令已结束，暂时无法确认发行版是否已注册。",
        "The install command finished, but registration could not be verified yet.",
        "インストールコマンドは終了しましたが、登録を確認できませんでした。"),
    ("正在准备任务", "Preparing the task", "タスクを準備しています"),
    ("这项任务已有执行记录，请在任务中心核对结果。",
        "This task already has an execution record. Check the result in the task center.",
        "このタスクには実行記録があります。タスクセンターで結果を確認してください。"),
];

const ERROR_PREFIXES: &[(&str, &str, &str)] = &[
    ("已安装 · ", "Installed · ", "インストール済み · "),
    ("Hermes 已安装 · ", "Hermes installed · ", "Hermes インストール済み · "),
    ("已打开 Hermes 配置面板 · ", "Opened Hermes dashboard · ", "Hermes ダッシュボードを開きました · "),
    ("Hermes 配置面板提前退出（", "Hermes dashboard exited early (", "Hermes ダッシュボードが終了しました（"),
    ("等待本机 Hermes 配置面板超时。", "Hermes dashboard timed out.", "Hermes ダッシュボードがタイムアウトしました。"),
    ("当前 WSL 配置：", "Current WSL setting: ", "現在の WSL 設定："),
    ("SSH 未进入运行状态：", "SSH did not start: ", "SSH を起動できません："),
    ("SSH 尚未确认关闭：", "SSH shutdown unconfirmed: ", "SSH の停止を確認できません："),
    ("导入未完成。请检查 WSL 注册状态和目标目录后再重试。", "Import incomplete. Check registration and destination before retrying.", "インポート未完了です。登録状態と保存先を確認してください。"),
    ("连接成功 · ", "Connected · ", "接続成功 · "),
    ("目标已响应，但不支持 HEAD 探测 · ", "The server responded but does not support HEAD · ", "サーバーは応答しましたが、HEAD に対応していません · "),
    ("Hermes 安装未完成。安装日志位于该实例当前用户的 ~/.hermes/logs/install.log。", "Hermes installation did not finish. Check ~/.hermes/logs/install.log in the distribution.", "Hermes のインストールが完了しませんでした。ディストリビューションの ~/.hermes/logs/install.log を確認してください。"),
    ("移动已完成。当前注册目录：", "Move complete. Current registration directory: ", "移動が完了しました。現在の登録ディレクトリ："),
    ("归档读写失败：", "Archive read or write failed: ", "アーカイブの読み書きに失敗しました："),
    ("无法启动 WSL 流式导出：", "Could not start streaming the WSL export: ", "WSL エクスポートのストリーミングを開始できません："),
    ("WSL 流式导出失败。", "Streaming the WSL export failed. ", "WSL エクスポートのストリーミングに失敗しました。"),
    ("无法提交备份，请确认目标文件不存在：", "Could not save backup. Check that the file does not exist: ", "バックアップを保存できません。ファイルが存在しないことを確認してください："),
    ("无法启动 wsl.exe：", "Could not start wsl.exe: ", "wsl.exe を起動できません："),
    ("无法读取 WSL 命令状态：", "Could not read the WSL command status: ", "WSL コマンドの状態を取得できません："),
    ("WSL 命令失败（", "WSL command failed (", "WSL コマンドが失敗しました（"),
    ("无法读取或保存任务队列：", "Could not read or save the task queue: ", "タスクキューを読み取りまたは保存できません："),
    ("另一个窗口正在管理任务队列：", "Another window is managing the task queue: ", "別のウィンドウがタスクキューを管理しています："),
    ("无法取得任务锁，请确认其他 WSL Desktop 窗口没有正在执行的任务。",
        "Could not acquire the task lock. Check that no other WSL Desktop window is running a task. ",
        "タスクロックを取得できません。他の WSL Desktop ウィンドウがタスクを実行していないか確認してください。"),
    ("指定的编辑器可执行文件不存在：", "Specified editor executable does not exist: ", "指定されたエディターの実行ファイルが存在しません："),
    ("未知的空间回收模式：", "Unknown space reclaim mode: ", "不明な領域解放モードです："),
    ("执行 fstrim 失败：", "fstrim failed: ", "fstrim の実行に失敗しました："),
    ("无法请求管理员权限执行 VHDX 压缩（", "Failed to request administrator elevation for VHDX compaction (", "VHDX 圧縮の管理者昇格を要求できませんでした（"),
    ("离线压缩 VHDX 失败（", "Offline VHDX compaction failed (", "オフライン VHDX 圧縮に失敗しました（"),
];

const TASK_RESULTS: &[(&str, &str, &str)] = &[
    ("已安装并注册。", "Installed and registered “{name}”.", "「{name}」をインストールし、登録しました。"),
    ("已注册，可在「我的发行版」打开。", "“{name}” is already registered and can be opened from My distributions.", "「{name}」は登録済みです。「マイディストリビューション」から開けます。"),
    ("已通过 VHDX 注册为 WSL 2 新发行版。", "Registered “{name}” as a new WSL 2 distribution from its VHDX.", "「{name}」を VHDX から新しい WSL 2 ディストリビューションとして登録しました。"),
];

fn render_task_result(language: u8, message: &str) -> Option<String> {
    let pick = |en, ja| if language == 2 { ja } else { en };
    if let Some(backup) = message.strip_prefix("备份已保存：") {
        let (path, stats) = backup.strip_suffix('）')?.rsplit_once('（')?;
        let stats = match stats.split_once(" · 压缩率 ") {
            Some((size, ratio)) => format!("{size} · {} {ratio}", pick("compression ratio", "圧縮率")),
            None => stats.to_owned(),
        };
        return Some(format!("{}{path} ({stats})", pick("Backup saved: ", "バックアップを保存しました：")));
    }

    let (name, status) = message.strip_prefix('「')?.rsplit_once('」')?;
    if let Some(rest) = status.strip_prefix("空间回收已完成（") {
        if let Some((mode_zh, detail)) = rest.split_once("）：磁盘实际占用 ") {
            let mode = match mode_zh {
                "离线安全压缩" => pick("offline compaction", "オフライン圧縮"),
                "稀疏模式" => pick("sparse mode", "スパースモード"),
                other => other,
            };
            if let Some((sizes, tail)) = detail.strip_suffix("）。").and_then(|s| s.split_once("（释放 ")) {
                if let Some((freed, logical)) = tail.split_once("，逻辑上限 ") {
                    return Some(if language == 2 {
                        format!("「{name}」の領域を解放しました（{mode}）：実使用量 {sizes}（{freed} 解放・論理上限 {logical}）。")
                    } else {
                        format!("Reclaimed space for “{name}” ({mode}): allocated {sizes} (freed {freed}, logical cap {logical}).")
                    });
                }
            }
        }
    }
    if let Some(rest) = status.strip_prefix("已完成") {
        if let Some((mode_zh, detail)) = rest.split_once("：磁盘实际占用 ") {
            let mode = match mode_zh {
                "离线安全压缩" => pick("offline compaction", "オフライン圧縮"),
                "稀疏模式" => pick("sparse mode", "スパースモード"),
                other => other,
            };
            if let Some((allocated, logical)) = detail
                .strip_suffix("，暂无可立即释放的空闲空间）。")
                .and_then(|s| s.split_once("（逻辑上限 "))
            {
                return Some(if language == 2 {
                    format!("「{name}」の{mode}が完了しました：実使用量 {allocated}（論理上限 {logical}・今すぐ解放できる空き領域はありません）。")
                } else {
                    format!("Completed {mode} for “{name}”: allocated {allocated} (logical cap {logical}, no immediate free space to reclaim).")
                });
            }
        }
    }
    // Historical compatibility for v0.3.7 VHDX reclaim messages in tasks.json.
    if let Some(rest) = status.strip_prefix("空间回收已完成：VHDX ") {
        if let Some((sizes, freed)) = rest.strip_suffix("）。").and_then(|s| s.split_once("（释放 ")) {
            return Some(if language == 2 {
                format!("「{name}」の領域を解放しました：VHDX {sizes}（{freed} 解放）。")
            } else {
                format!("Reclaimed space for “{name}”: VHDX {sizes} (freed {freed}).")
            });
        }
    }
    if let Some(size) = status.strip_prefix("已启用稀疏模式：VHDX 当前为 ").and_then(|s| s.strip_suffix("（暂无可立即释放的空闲空间）。")) {
        return Some(if language == 2 {
            format!("「{name}」のスパース VHDX を有効にしました：現在 {size}（今すぐ解放できる空き領域はありません）。")
        } else {
            format!("Enabled sparse VHDX for “{name}”: currently {size} (no immediate free space to reclaim).")
        });
    }
    if let Some(version) = status.strip_prefix("已作为 WSL ")
        .and_then(|text| text.strip_suffix(" 新发行版注册，并已通过启动校验。"))
        .filter(|value| matches!(*value, "1" | "2"))
    {
        return Some(if language == 2 {
            format!("「{name}」を新しい WSL {version} ディストリビューションとして登録し、起動を確認しました。")
        } else {
            format!("Registered “{name}” as a new WSL {version} distribution and verified startup.")
        });
    }
    TASK_RESULTS.iter().find_map(|&(zh, en, ja)| {
        (status == zh).then(|| pick(en, ja).replace("{name}", name))
    })
}

pub fn notice(message: &str) -> String {
    render_notice(language_index(), message)
}

/// Lazy UI notice rendered only for the currently active language.
#[derive(Clone, Debug, Default)]
pub enum Notice {
    #[default]
    Empty,
    Raw(String),
    Key {
        id: &'static str,
        args: Vec<(&'static str, String)>,
    },
    Error {
        id: &'static str,
        error: String,
    },
    Progress {
        stage: &'static str,
        done: u64,
        total: Option<u64>,
        speed: Option<u64>,
    },
    Composite(Vec<Notice>),
    Diagnostic(Vec<(&'static str, Result<String, String>)>),
    DistroRegistered {
        name: String,
        version: Option<u8>,
    },
}

impl Notice {
    pub fn key(id: &'static str, args: &[(&'static str, &str)]) -> Self {
        Self::Key {
            id,
            args: args.iter().map(|&(k, v)| (k, v.to_owned())).collect(),
        }
    }

    pub fn raw(source: &str) -> Self {
        if source.is_empty() {
            Self::Empty
        } else {
            Self::Raw(source.to_owned())
        }
    }

    pub fn error(id: &'static str, error: &str) -> Self {
        Self::Error {
            id,
            error: error.to_owned(),
        }
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub fn render_current(&self) -> String {
        self.render(language_index())
    }

    pub fn render(&self, lang: u8) -> String {
        match self {
            Self::Empty => String::new(),
            Self::Raw(source) => render_notice(lang, source),
            Self::Key { id, args } => {
                let refs: Vec<(&str, &str)> =
                    args.iter().map(|(k, v)| (*k, v.as_str())).collect();
                render(lang, id, &refs)
            }
            Self::Error { id, error } => {
                let translated = render_notice(lang, error);
                render(lang, id, &[("error", &translated)])
            }
            Self::Progress { stage, done, total, speed } => {
                let stage = render_notice(lang, stage);
                let fraction = total
                    .filter(|&t| t > 0)
                    .map_or(-1.0, |t| (*done as f32 / t as f32).min(1.0));
                let speed_text = speed
                    .filter(|&s| s > 0)
                    .map_or(String::new(), |s| format!(" · {}/s", wsl_core::format_bytes(s)));
                if fraction >= 0.0 {
                    format!("{stage} · {:.0}%{speed_text}", fraction * 100.0)
                } else if *done > 0 {
                    render(
                        lang,
                        "task.processed",
                        &[
                            ("stage", &stage),
                            ("amount", &wsl_core::format_bytes(*done)),
                            ("speed", &speed_text),
                        ],
                    )
                } else {
                    stage
                }
            }
            Self::Composite(parts) => parts
                .iter()
                .map(|part| part.render(lang))
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
            Self::Diagnostic(report) => report
                .iter()
                .map(|(flag, output)| {
                    let text = output.as_ref().map_or_else(
                        |error| render_notice(lang, error),
                        |text| text.trim().to_owned(),
                    );
                    format!("wsl {flag}\n{text}")
                })
                .collect::<Vec<_>>()
                .join("\n\n"),
            Self::DistroRegistered { name, version } => {
                let ver = version.map_or_else(
                    || render(lang, "task.version_unknown", &[]),
                    |v| format!("WSL {v}"),
                );
                render(lang, "task.registered", &[("name", name), ("version", &ver)])
            }
        }
    }
}

/// Translate application text while leaving the underlying diagnostic intact.
pub fn render_notice(language: u8, message: &str) -> String {
    if language == 0 { return message.to_owned(); }
    let ja = language == 2;
    if let Some(error) = message.strip_prefix("任务记录不可用：") {
        return render(language, "task.journal_unavailable", &[("error", error)]);
    }
    if let Some(error) = message.strip_prefix("日志管理失败：") {
        return render(language, "logs.error", &[("error", error)]);
    }
    if let Some((key, value)) = message.strip_prefix("无效的 ").and_then(|rest| rest.split_once(" 选项：")) {
        return if ja {
            format!("無効な {key} オプション：{value}")
        } else {
            format!("Invalid {key} option: {value}")
        };
    }
    if let Some((section, _)) = message
        .strip_prefix(".wslconfig 中有多个 [")
        .and_then(|rest| rest.split_once("] 区段，请先合并。"))
    {
        return if ja {
            format!(".wslconfig に複数の [{section}] セクションがあります。先に統合してください。")
        } else {
            format!("Multiple [{section}] sections exist in .wslconfig. Merge them first.")
        };
    }
    if let Some(label) = message.strip_suffix("未发生变化，无需修改 .wslconfig。") {
        let translated_label = match label {
            "资源设置" => if ja { "リソース設定" } else { "Resource settings" },
            "WSL 2 高级配置" => if ja { "WSL 2 詳細設定" } else { "WSL 2 advanced settings" },
            "WSL 自动代理设置" => if ja { "WSL 自動プロキシ設定" } else { "WSL auto proxy settings" },
            other => other,
        };
        return if ja {
            format!("{translated_label}は変更されていないため、.wslconfig を更新しませんでした。")
        } else {
            format!("{translated_label} unchanged; .wslconfig was not modified.")
        };
    }
    if let Some(rest) = message.strip_prefix("已用 ").or_else(|| message.strip_prefix("已向 ")) {
        let (path_prefix, after_who) = if message.starts_with("已用 ") {
            let (path, tail) = rest.split_once(" 向 ").unwrap_or(("", rest));
            (Some(path), tail)
        } else {
            (None, rest)
        };
        if let Some((editor, status)) = after_who.split_once(" 发出连接请求") {
            let core = if status == "，WSL 扩展已安装。" {
                if ja {
                    format!("接続を要求しました。{editor} の WSL 拡張機能はインストール済みです。")
                } else {
                    format!("Connection requested. The {editor} WSL extension is installed.")
                }
            } else if let Some(ext) = status
                .strip_prefix("，但尚未安装 WSL 扩展。请在扩展面板安装 ")
                .and_then(|s| s.strip_suffix("，否则无法连接。"))
            {
                if ja {
                    format!("接続には {editor} で {ext} をインストールしてください。")
                } else {
                    format!("Connection requested, but the WSL extension is missing. Install {ext} in {editor} to connect.")
                }
            } else if let Some(err) = status.strip_prefix("。无法确认 WSL 扩展：") {
                if ja {
                    format!("{editor} を起動しました。WSL 拡張機能を確認できません：{err}")
                } else {
                    format!("{editor} launched. Could not verify the WSL extension: {err}")
                }
            } else {
                String::new()
            };
            if !core.is_empty() {
                return match path_prefix {
                    Some(path) => format!("{path} · {core}"),
                    None => core,
                };
            }
        }
    }
    if let Some((editor, err)) = message.strip_prefix("无法运行 ").and_then(|s| s.split_once(" 扩展查询：")) {
        return if ja {
            format!("{editor} の拡張機能クエリを実行できません：{err}")
        } else {
            format!("Could not query {editor} extensions: {err}")
        };
    }
    if let Some(editor) = message.strip_prefix("无法读取 ").and_then(|s| s.strip_suffix(" 扩展列表。")) {
        return if ja {
            format!("{editor} の拡張機能一覧を取得できません。")
        } else {
            format!("Could not read the {editor} extension list.")
        };
    }
    if let Some(editor) = message.strip_suffix(" 扩展查询超时。") {
        return if ja {
            format!("{editor} の拡張機能クエリがタイムアウトしました。")
        } else {
            format!("{editor} extension query timed out.")
        };
    }
    if let Some(editor) = message.strip_suffix(" 扩展查询没有成功返回。") {
        return if ja {
            format!("{editor} の拡張機能クエリが正常に終了しませんでした。")
        } else {
            format!("{editor} extension query did not succeed.")
        };
    }
    if let Some((result, error)) = message.split_once("\n更新临时归档记录失败：") {
        let warning = if ja { "一時アーカイブの記録を更新できません：" } else { "Could not update temporary archive record: " };
        return format!("{}\n{warning}{error}", render_notice(language, result));
    }
    if let Some((name, original)) = message.strip_prefix('「')
        .and_then(|s| s.strip_suffix("」仍保留，请核对文件与默认用户。"))
        .and_then(|s| s.split_once("」已在新位置通过启动校验。原实例「")) {
        return if ja { format!("「{name}」の起動を確認しました。「{original}」は保持されています。ファイルと既定のユーザーを確認してください。") }
            else { format!("Verified startup of {name} at the new location. Kept {original}. Check files and the default user.") };
    }
    for (prefix, suffix, en, jp) in [
        ("发行版中不存在用户「", "」。", "User {} does not exist in this distribution.", "ユーザー「{}」が存在しません。"),
        ("写入后读回的用户是「", "」，与预期不一致。", "Unexpected user after saving: {}", "保存後のユーザー「{}」が指定と異なります。"),
        ("暂时无法确认「", "」是否已启动。请刷新查看实时状态。", "Could not confirm startup of {}. Refresh to check.", "「{}」の起動を確認できません。更新してください。"),
        ("暂时无法确认「", "」是否已停止。请刷新查看实时状态。", "Could not confirm shutdown of {}. Refresh to check.", "「{}」の停止を確認できません。更新してください。"),
        ("队列已满，最多可保存 ", " 项（含正在执行的队首任务）。", "Queue full. Limit: {} tasks including the running task.", "キューは実行中を含めて最大 {} 件です。"),
    ] {
        if let Some(value) = message.strip_prefix(prefix).and_then(|s| s.strip_suffix(suffix)) {
            return (if ja { jp } else { en }).replace("{}", value);
        }
    }
    if let Some(path) = message.strip_suffix(" · 当前使用 WSL 默认资源设置。") {
        return format!("{path} · {}", if ja { "WSL の既定値を使用中" } else { "Using WSL resource defaults" });
    }
    if let Some(path) = message.strip_suffix(" · 当前未配置额外 WSL 2 高级选项。") {
        return format!("{path} · {}", if ja { "追加の WSL 2 詳細設定は未構成です。" } else { "No extra WSL 2 advanced options configured." });
    }
    if message.starts_with("连接成功 · ") || message.starts_with("目标已响应，但不支持 HEAD 探测 · ") {
        let translated = message.replace("自定义代理设置", if ja { "カスタムプロキシ設定" } else { "Custom proxy settings" })
            .replace("自定义代理", if ja { "カスタムプロキシ" } else { "Custom proxy" })
            .replace("按绕过名单直连", if ja { "除外リストによる直接接続" } else { "Bypassed proxy" })
            .replace("Windows 系统设置", if ja { "Windows 設定" } else { "Windows settings" })
            .replace("直连", if ja { "直接接続" } else { "Direct" }).replace("耗时 ", "").replace(" 秒", " s");
        for &(zh, en, jp) in ERROR_PREFIXES {
            if let Some(rest) = translated.strip_prefix(zh) { return format!("{}{rest}", if ja { jp } else { en }); }
        }
    }
    if message.starts_with("注册目录：") || message.starts_with("SSH 服务 ") || message.starts_with("资源设置已保存") || message.starts_with("WSL 自动代理设置已保存") || message.starts_with("WSL 2 高级配置已保存") {
        let mut output = message.to_owned();
        for (zh, en, jp) in [
            ("无法读取（可能是 WSL 1 或自定义磁盘）", "Unavailable (WSL 1 or custom disk)", "取得できません（WSL 1 またはカスタムディスク）"),
            ("发行版已停止，启动后可读取 Linux 磁盘用量。", "Start the distribution to view Linux disk usage.", "Linux ディスク使用量を表示するには起動してください。"),
            ("运行状态未知，暂时无法读取 Linux 磁盘用量。", "Linux disk usage unavailable because the running state is unknown.", "稼働状態が不明なため Linux ディスク使用量を取得できません。"),
            ("监听信息暂不可用：", "Listener details unavailable: ", "待受情報を取得できません："),
            ("未能读取监听地址，请确认 ss 或 ip 命令可用，并且 SSH 服务已启动。", "Check that ss or ip is available and the SSH service is running.", "ss または ip が使用可能で SSH サービスが起動しているか確認してください。"),
            ("从 Windows 用 ssh 用户名@地址 连接；能否跨主机访问还取决于 WSL 网络模式与主机防火墙。", "Connect from Windows with ssh user@address. Remote access depends on WSL networking and the host firewall.", "Windows から ssh ユーザー名@アドレス で接続します。外部からの接続は WSL ネットワークとホストのファイアウォールに依存します。"),
            ("注册目录：", "Registered directory: ", "登録先："),
            ("磁盘实际占用：", "Allocated on disk: ", "実ディスク使用量："),
            ("（逻辑上限 ", " (logical cap ", "（論理上限 "),
            ("，稀疏模式）", ", sparse)", "・スパース）"),
            ("）\n", ")\n", "）\n"),
            ("Linux 根文件系统：总容量 ", "Linux root filesystem: total ", "Linux ルート：合計 "),
            (" · 已用 ", " · Used ", " · 使用済み "), (" · 可用 ", " · Available ", " · 空き "),
            ("Linux 磁盘用量暂不可用：", "Linux usage unavailable: ", "Linux 使用量を取得できません："),
            ("SSH 服务 ", "SSH service ", "SSH サービス "), ("；SSH 套接字正在监听", " · SSH socket listening", " · SSH ソケット待受中"),
            ("发行版内地址 ", "Distribution addresses ", "ディストリビューションのアドレス "),
            ("只监听回环地址，发行版外的客户端无法连接。请检查 SSH 套接字或服务的监听设置。", "Loopback only. Check SSH socket or service bindings.", "ループバックのみです。SSH ソケットまたはサービスの設定を確認してください。"),
            ("资源设置已保存。", "Resources saved. ", "リソース設定を保存しました。"),
            ("WSL 自动代理设置已保存。", "WSL auto proxy saved. ", "WSL 自動プロキシ設定を保存しました。"),
            ("WSL 2 高级配置已保存。", "WSL 2 advanced settings saved. ", "WSL 2 詳細設定を保存しました。"),
            ("下次停止全部 WSL 并重新启动后生效。", "Restart all WSL instances to apply. ", "全 WSL の再起動後に適用されます。"),
            ("原配置备份：", "Backup: ", "バックアップ："),
        ] { output = output.replace(zh, if ja { jp } else { en }); }
        return output;
    }
    let (heading, detail) = message.split_once('\n').unwrap_or((message, ""));
    for &(zh, en, ja) in MESSAGES {
        if heading == zh {
            let translated = if language == 2 { ja } else { en };
            return match message.split_once('\n') {
                Some(_) if zh.starts_with("正在显示") => format!("{translated}\n{}", render_notice(language, detail)),
                Some(_) => format!("{translated}\n{detail}"),
                None => translated.to_owned(),
            };
        }
    }
    for &(zh, en, ja) in ERROR_PREFIXES {
        if let Some(suffix) = message.strip_prefix(zh) {
            let translated = if language == 2 { ja } else { en };
            if zh == "WSL 命令失败（" && language == 1 {
                if let Some((code, detail)) = suffix.split_once('）') {
                    return format!("{translated}{code}){detail}");
                }
            }
            return format!("{translated}{suffix}");
        }
    }
    render_task_result(language, message).unwrap_or_else(|| message.to_owned())
}

const ENTRIES: &[(&str, &str, &str, &str)] = &[
    (
        "cancel.cleaning",
        "正在取消，清理临时文件…",
        "Cancelling and cleaning up temporary files…",
        "キャンセル中。一時ファイルを削除しています…",
    ),
    (
        "catalog.count",
        "{count} 个可选发行版 · 来源为 WSL 官方目录",
        "{count} distributions available · from the official WSL catalog",
        "{count} 個のディストリビューション · WSL 公式カタログ由来",
    ),
    (
        "catalog.failed",
        "无法加载在线目录。\n{error}",
        "Could not load the online catalog.\n{error}",
        "オンラインカタログを読み込めません。\n{error}",
    ),
    (
        "catalog.installing",
        "正在安装「{name}」…",
        "Installing “{name}”…",
        "「{name}」をインストールしています…",
    ),
    (
        "catalog.reading",
        "正在读取 WSL 官方目录…",
        "Reading the official WSL catalog…",
        "WSL 公式カタログを読み込んでいます…",
    ),
    ("dialog.filter_archive", "压缩归档", "Compressed archive", "圧縮アーカイブ"),
    ("dialog.filter_backup", "WSL 备份", "WSL backup", "WSL バックアップ"),
    ("dialog.filter_tar", "TAR 归档", "TAR archive", "TAR アーカイブ"),
    ("dialog.filter_vscode", "支持的编辑器", "Supported Editors", "対応エディター"),
    (
        "dialog.name_install",
        "WSL-新发行版",
        "WSL-New-Distro",
        "WSL-新規ディストリビューション",
    ),
    ("dialog.name_move", "WSL-移入", "WSL-Moved", "WSL-移動先"),
    ("dialog.name_new", "WSL-新实例", "WSL-New", "WSL-新規"),
    ("dialog.pick_backup", "选择备份文件", "Choose a backup file", "バックアップファイルを選択"),
    ("dialog.pick_code", "选择编辑器可执行文件", "Choose Editor Executable", "エディターの実行ファイルを選択"),
    (
        "dialog.pick_install_parent",
        "选择安装目录的上级文件夹",
        "Choose the parent folder for the installation",
        "インストール先の親フォルダーを選択",
    ),
    ("dialog.pick_log_dir", "选择日志目录", "Choose the log folder", "ログフォルダーを選択"),
    (
        "dialog.pick_parent",
        "选择新目录的上级文件夹",
        "Choose the parent folder for the new directory",
        "新しいディレクトリの親フォルダーを選択",
    ),
    ("dialog.save_backup", "保存 WSL 备份", "Save a WSL backup", "WSL バックアップを保存"),
    (
        "distro.disk_unavailable",
        "「{name}」的虚拟磁盘不存在、为空或无法读取。请检查路径，请勿注销发行版：{path}",
        "The virtual disk for {name} is missing, empty or inaccessible. Check this path before unregistering anything: {path}",
        "「{name}」の仮想ディスクが存在しないか、空または読み取り不能です。登録を解除せずにパスを確認してください：{path}",
    ),
    (
        "distro.made_default",
        "「{target}」已设为默认发行版。直接运行 wsl 将进入该实例。",
        "“{target}” is now the default distribution. Running wsl enters it directly.",
        "「{target}」を既定のディストリビューションに設定しました。wsl を実行するとこのインスタンスに入ります。",
    ),
    (
        "distro.unregistered",
        "「{target}」已注销并从 WSL 移除。",
        "“{target}” was unregistered and removed from WSL.",
        "「{target}」の登録を解除し、WSL から削除しました。",
    ),
    ("editor.auto", "自动检测", "Auto-detect", "自動検出"),
    ("editor.custom", "自定义路径", "Custom path", "カスタムパス"),
    (
        "editor.default_saved",
        "已将「{editor}」设为默认编辑器。",
        "Set “{editor}” as the default editor.",
        "「{editor}」を既定のエディターに設定しました。",
    ),
    (
        "editor.invalid",
        "请选择有效的受支持编辑器可执行文件。",
        "Select a valid supported editor executable.",
        "有効な対応エディターの実行ファイルを選択してください。",
    ),
    (
        "editor.reset_auto",
        "已恢复自动检测默认编辑器。",
        "Restored automatic default editor detection.",
        "既定のエディター設定を自動検出に戻しました。",
    ),
    (
        "hermes.checking",
        "正在检测专用实例…",
        "Checking the dedicated instance…",
        "専用インスタンスを確認しています…",
    ),
    (
        "hermes.installing",
        "正在安装 Hermes…",
        "Installing Hermes…",
        "Hermes をインストールしています…",
    ),
    (
        "hermes.starting_panel",
        "正在启动本机配置面板…",
        "Starting the local configuration panel…",
        "ローカル設定パネルを起動しています…",
    ),
    (
        "hermes.stopping_panel",
        "正在停止本机配置面板…",
        "Stopping the local configuration panel…",
        "ローカル設定パネルを停止しています…",
    ),
    ("kind.backup", "备份发行版", "Back up distribution", "ディストリビューションをバックアップ"),
    ("kind.clone", "克隆发行版", "Clone distribution", "ディストリビューションを複製"),
    (
        "kind.compact",
        "回收磁盘空间（离线压缩）",
        "Reclaim disk space (offline compact)",
        "ディスク領域を解放（オフライン圧縮）",
    ),
    (
        "kind.compact_sparse",
        "回收磁盘空间（稀疏模式）",
        "Reclaim disk space (sparse)",
        "ディスク領域を解放（スパース）",
    ),
    ("kind.hermes_env", "创建 Hermes 环境", "Create Hermes environment", "Hermes 環境を作成"),
    ("kind.hermes_install", "安装 Hermes", "Install Hermes", "Hermes をインストール"),
    ("kind.install", "在线安装", "Online install", "オンラインインストール"),
    ("kind.migrate", "搬迁 WSL 1", "Migrate WSL 1", "WSL 1 を移行"),
    ("kind.move", "移动发行版", "Move distribution", "ディストリビューションを移動"),
    ("kind.resize", "扩容虚拟磁盘", "Resize virtual disk", "仮想ディスクを拡張"),
    ("kind.restore", "还原发行版", "Restore distribution", "ディストリビューションを復元"),
    (
        "logs.cleaned",
        "清理完成。删除 {count} 个旧日志，释放 {bytes} 字节。",
        "Cleanup finished. Removed {count} old logs, freeing {bytes} bytes.",
        "クリーンアップ完了。古いログを {count} 件削除し、{bytes} バイトを解放しました。",
    ),
    ("logs.empty", "日志目录中暂无运行日志。", "No application logs were found.", "実行ログが見つかりません。"),
    (
        "logs.error",
        "日志管理失败：{error}",
        "Log management failed: {error}",
        "ログ管理に失敗しました：{error}",
    ),
    (
        "logs.history_copied",
        "设置已保存。旧日志已复制 {copied} 个，同名跳过 {skipped} 个，失败 {failed} 个。原件仍在旧目录。",
        "Settings saved. Copied {copied} logs, skipped {skipped} existing names, and encountered {failed} failures. Originals remain in the old folder.",
        "設定を保存しました。{copied} 件をコピーし、同名の {skipped} 件をスキップしました。失敗は {failed} 件です。元のログは旧フォルダーに残っています。",
    ),
    (
        "logs.open_failed",
        "无法打开日志目录：{error}",
        "Could not open the log folder: {error}",
        "ログフォルダーを開けません：{error}",
    ),
    (
        "logs.saved",
        "日志设置已保存，新日志将写入所选目录。",
        "Log settings saved. New logs will be written to the selected folder.",
        "ログ設定を保存しました。新しいログは選択したフォルダーに書き込まれます。",
    ),
    (
        "logs.summary_detail",
        "级别 {level} · 单文件上限 {size} MiB · 上次清理 {last} · 下次计划 {next}",
        "Level {level} · {size} MiB per file · last cleanup {last} · next {next}",
        "レベル {level} · 1 ファイルあたり {size} MiB · 前回のクリーンアップ {last} · 次回 {next}",
    ),
    (
        "logs.summary_first",
        "级别 {level} · 单文件上限 {size} MiB · 首次自动清理将在启动或后台检查时执行。",
        "Level {level} · {size} MiB per file · the first automatic cleanup runs at startup or during a background check.",
        "レベル {level} · 1 ファイルあたり {size} MiB · 最初の自動クリーンアップは起動時またはバックグラウンド確認時に実行されます。",
    ),
    ("logs.unknown_time", "未知", "unknown", "不明"),
    (
        "manage.failed",
        "操作未完成：{error}",
        "Operation could not be completed: {error}",
        "操作を完了できませんでした：{error}",
    ),
    ("manage.working", "正在处理，请等待…", "Working, please wait…", "処理中です。お待ちください…"),
    ("mcp.copied", "配置已复制到剪贴板。", "Configuration copied to the clipboard.", "設定をクリップボードにコピーしました。"),
    (
        "mcp.copy_failed",
        "无法复制到剪贴板：{error}",
        "Could not copy to the clipboard: {error}",
        "クリップボードにコピーできません：{error}",
    ),
    (
        "probe.failed",
        "无法读取系统信息：{error}",
        "Could not read system information: {error}",
        "システム情報を読み取れません：{error}",
    ),
    (
        "probe.reading",
        "正在读取「{target}」的系统信息…",
        "Reading system information for “{target}”…",
        "「{target}」のシステム情報を読み取っています…",
    ),
    (
        "probe.recognized",
        "已识别「{target}」：{name}",
        "Identified “{target}”: {name}",
        "「{target}」を識別しました：{name}",
    ),
    (
        "probe.starting",
        "正在启动「{target}」并读取系统信息…",
        "Starting “{target}” to read its system information…",
        "「{target}」を起動してシステム情報を読み取っています…",
    ),
    ("proxy.checking", "正在检查连接…", "Checking the connection…", "接続を確認しています…"),
    (
        "proxy.read_failed",
        "无法读取代理设置：{error}",
        "Could not read proxy settings: {error}",
        "プロキシ設定を読み取れません：{error}",
    ),
    ("proxy.reading", "正在读取或保存设置…", "Reading or saving settings…", "設定を読み取りまたは保存しています…"),
    (
        "proxy.saved",
        "应用测试代理已保存。可点击「测试连接」验证。",
        "The proxy for connection tests was saved. Use “Test connection” to verify it.",
        "接続テスト用プロキシを保存しました。「接続テスト」で確認できます。",
    ),
    ("queue.added", "已加入队列 · {count} 项", "Added to the queue · {count} tasks", "キューに追加しました · {count} 件"),
    ("queue.cancelled", "任务已取消，队列已暂停。", "Task cancelled. Queue paused.", "タスクをキャンセルし、キューを一時停止しました。"),
    (
        "queue.cannot_start",
        "无法开始这项任务，队列已暂停。详情请查看上方任务结果。",
        "This task could not start, so the queue is paused. See the result above for details.",
        "このタスクを開始できなかったため、キューを一時停止しました。詳細は上の結果を確認してください。",
    ),
    ("queue.job_failed", "任务执行失败，队列已暂停。", "The task failed. The queue is paused.", "タスクに失敗したため、キューを一時停止しました。"),
    (
        "task.advice_backup",
        "若备份文件已存在，请先核对文件完整性，再决定是否用新文件名重试。",
        "If the backup file already exists, verify its integrity before deciding whether to retry with a new name.",
        "バックアップファイルが既に存在する場合は、整合性を確認してから新しい名前で再試行するか決めてください。",
    ),
    (
        "task.advice_directory",
        "若新实例已注册，请先核对注册目录，再从「我的发行版」检查能否启动。若只有目标目录，请先检查内容，重试时选一个新目录。",
        "If the new instance is registered, verify its directory first, then check that it starts from “My distributions”. If only the target directory exists, inspect its contents and choose a new directory when retrying.",
        "新しいインスタンスが登録済みなら、まず登録ディレクトリを確認し、「マイディストリビューション」から起動できるか確かめてください。対象ディレクトリだけが存在する場合は内容を確認し、再試行時に新しいディレクトリを選んでください。",
    ),
    (
        "task.advice_disk",
        "请到「资源与备份」检查当前磁盘容量，再决定是否重试。",
        "Check current disk capacity in “Resources and backups” before deciding whether to retry.",
        "「リソースとバックアップ」で現在のディスク容量を確認してから、再試行するか決めてください。",
    ),
    (
        "task.already_recorded",
        "这项任务已有执行记录，请在任务中心核对结果。",
        "This task already has an execution record. Check the result in the task center.",
        "このタスクには実行記録があります。タスクセンターで結果を確認してください。",
    ),
    ("task.default_location", "WSL 默认位置", "WSL default location", "WSL 既定の場所"),
    (
        "task.journal_unavailable",
        "任务记录不可用：{error}",
        "Task records are unavailable: {error}",
        "タスク記録を利用できません：{error}",
    ),
    (
        "task.lock_failed",
        "无法取得任务锁，请确认其他 WSL Desktop 窗口没有正在执行的任务。{error}",
        "Could not acquire the task lock. Check that no other WSL Desktop window is running a task. {error}",
        "タスクロックを取得できません。他の WSL Desktop ウィンドウがタスクを実行していないか確認してください。{error}",
    ),
    (
        "task.not_registered",
        "当前找不到已注册的「{name}」。",
        "The registered “{name}” could not be found.",
        "登録済みの「{name}」が見つかりません。",
    ),
    (
        "task.old_record",
        "旧记录没有可自动核对的实例或路径信息。",
        "This older record has no instance or path information to verify automatically.",
        "この古い記録には自動確認できるインスタンスやパスの情報がありません。",
    ),
    ("task.preparing", "正在准备任务", "Preparing the task", "タスクを準備しています"),
    ("task.processed", "{stage} · 已处理 {amount}{speed}", "{stage} · {amount} processed{speed}", "{stage} · {amount} 処理済み{speed}"),
    (
        "task.record_missing",
        "找不到这条待核对记录，请刷新任务中心。",
        "This pending record was not found. Refresh the task center.",
        "この確認待ちの記録が見つかりません。タスクセンターを更新してください。",
    ),
    ("task.registered", "「{name}」已注册（{version}）。", "“{name}” is registered ({version}).", "「{name}」は登録済みです（{version}）。"),
    ("task.registered_dir", "当前注册目录：{path}", "Current registration directory: {path}", "現在の登録ディレクトリ：{path}"),
    (
        "task.registration_unavailable",
        "暂时无法读取 WSL 注册状态：{error}",
        "WSL registration state is temporarily unavailable: {error}",
        "WSL の登録状態を一時的に読み取れません：{error}",
    ),
    (
        "task.scratch_in_use",
        "临时归档可能仍由 WSL 使用，已保留：{path}",
        "A temporary archive may still be in use by WSL and was kept: {path}",
        "一時アーカイブは WSL がまだ使用している可能性があるため保持しました：{path}",
    ),
    (
        "task.scratch_kept",
        "临时归档可能仍由 WSL 使用，已保留。",
        "A temporary archive may still be in use by WSL and was kept.",
        "一時アーカイブは WSL がまだ使用している可能性があるため保持しました。",
    ),
    (
        "task.scratch_recovered",
        "已回收本任务创建的临时归档。",
        "Temporary archive created by this task was reclaimed.",
        "このタスクが作成した一時アーカイブを回収しました。",
    ),
    ("task.target_dir", "目标 {path}：目录存在。", "Target {path}: directory exists.", "対象 {path}：ディレクトリが存在します。"),
    ("task.target_file", "目标 {path}：文件存在，{size} 字节。", "Target {path}: file exists, {size} bytes.", "対象 {path}：ファイルが存在します（{size} バイト）。"),
    ("task.target_missing", "目标 {path}：路径不存在。", "Target {path}: path does not exist.", "対象 {path}：パスが存在しません。"),
    (
        "task.target_other",
        "目标 {path}：路径存在，但类型不适合直接重试。",
        "Target {path}: path exists but its type is unsuitable for a direct retry.",
        "対象 {path}：パスは存在しますが、直接再試行するには種類が適切ではありません。",
    ),
    ("task.target_unreadable", "无法读取目标 {path}：{error}", "Could not read target {path}: {error}", "対象 {path} を読み取れません：{error}"),
    ("task.version_unknown", "版本未知", "version unknown", "バージョン不明"),
    ("theme.save_failed", "无法保存外观设置：{error}", "Could not save appearance settings: {error}", "外観設定を保存できません：{error}"),
    ("user.current", "「{target}」的默认登录用户：{user}", "Default user for {target}: {user}", "{target} の既定ユーザー: {user}"),
    (
        "user.saved",
        "「{target}」的默认登录用户已设为 {user}。重启该发行版后生效。",
        "The default user for {target} is now {user}. Restart the distribution to apply the change.",
        "{target} の既定ユーザーを {user} に設定しました。再起動後に適用されます。",
    ),
    ("user.unknown", "未能读取「{target}」的默认登录用户。", "Could not read the default user for {target}.", "{target} の既定ユーザーを取得できませんでした。"),
];

/// Look up the three renderings of one message using binary search.
fn lookup(id: &str) -> Option<(&'static str, &'static str, &'static str)> {
    let idx = ENTRIES.binary_search_by_key(&id, |&(key, _, _, _)| key).ok()?;
    let (_, zh, en, ja) = ENTRIES[idx];
    Some((zh, en, ja))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localises_compact_and_new_diagnostic_messages() {
        let shrunk = render_notice(1, "「Ubuntu」空间回收已完成（离线安全压缩）：磁盘实际占用 10.00 GiB → 6.00 GiB（释放 4.00 GiB，逻辑上限 20.00 GiB）。");
        assert!(shrunk.contains("Reclaimed space") && shrunk.contains("offline compaction") && shrunk.contains("freed 4.00 GiB") && shrunk.contains("logical cap 20.00 GiB"), "{shrunk}");
        let unchanged = render_notice(2, "「Ubuntu」已完成稀疏模式：磁盘实际占用 4.00 GiB（逻辑上限 10.00 GiB，暂无可立即释放的空闲空间）。");
        assert!(unchanged.contains("スパースモード") && unchanged.contains("論理上限 10.00 GiB"), "{unchanged}");
        let disk = render_notice(1, "注册目录：D:\\WSL\\Ubuntu\n磁盘实际占用：4.00 GiB（逻辑上限 20.00 GiB，稀疏模式）\n发行版已停止，启动后可读取 Linux 磁盘用量。");
        assert!(disk.contains("Allocated on disk: 4.00 GiB (logical cap 20.00 GiB, sparse)"), "{disk}");
        let disk_regular = render_notice(1, "注册目录：D:\\WSL\\Ubuntu\n磁盘实际占用：4.00 GiB（逻辑上限 20.00 GiB）\n发行版已停止，启动后可读取 Linux 磁盘用量。");
        assert!(disk_regular.contains("Allocated on disk: 4.00 GiB (logical cap 20.00 GiB)\n"), "{disk_regular}");
        assert!(!disk_regular.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || matches!(c, '（' | '）')), "{disk_regular}");
        assert_eq!(render_notice(1, "无效的 networkingMode 选项：foo"), "Invalid networkingMode option: foo");
        assert_eq!(render_notice(2, "无效的 sparseVhd 选项：foo"), "無効な sparseVhd オプション：foo");
        assert!(render_notice(1, "已向 Cursor 发出连接请求，但尚未安装 WSL 扩展。请在扩展面板安装 anysphere.remote-wsl，否则无法连接。").contains("Install anysphere.remote-wsl in Cursor"));
        assert!(render_notice(1, "日志管理失败：disk full").contains("Log management failed: disk full"));
        assert!(render_notice(1, "WSL 2 高级配置已保存。下次停止全部 WSL 并重新启动后生效。").contains("WSL 2 advanced settings saved."));
        assert!(render_notice(1, "请输入大于 0 的有效磁盘容量（如 64 GiB、256GB 或 1TB）。").contains("greater than 0"));
        assert!(render(1, "hermes.stopping_panel", &[]).contains("Stopping"));
        assert_eq!(render_notice(1, "WSL 2 高级配置未发生变化，无需修改 .wslconfig。"), "WSL 2 advanced settings unchanged; .wslconfig was not modified.");

        // Ensure English renderings contain zero CJK leakage.
        for sample in [
            "无效的 networkingMode 选项：foo",
            "已向 Cursor 发出连接请求，WSL 扩展已安装。",
            "已用 C:/Cursor.exe 向 Cursor 发出连接请求，但尚未安装 WSL 扩展。请在扩展面板安装 anysphere.remote-wsl，否则无法连接。",
            "无法运行 VSCodium 扩展查询：timeout",
            "「Ubuntu」空间回收已完成（稀疏模式）：磁盘实际占用 8.00 GiB → 4.00 GiB（释放 4.00 GiB，逻辑上限 16.00 GiB）。",
            "发行版内未安装 fstrim，请先安装 util-linux（例如 sudo apt install util-linux）。",
            "已取消管理员授权，离线压缩未执行。",
            "WSL 2 高级配置未发生变化，无需修改 .wslconfig。",
            ".wslconfig 中有多个 [experimental] 区段，请先合并。",
        ] {
            let en = render_notice(1, sample);
            assert!(
                !en.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "CJK leaked into English translation of {sample:?}: {en:?}"
            );
        }
    }

    #[test]
    fn localized_results_preserve_paths_and_warnings() {
        let message = Notice::raw("「Test」已作为 WSL 2 新发行版注册，并已通过启动校验。\n更新临时归档记录失败：IO");
        assert!(message.render(1).contains("Registered") && message.render(1).ends_with("IO"));
        assert!(message.render(2).contains("一時アーカイブ"));
        assert!(render_notice(1, "已用 C:/Code.exe 向 VS Code 发出连接请求，WSL 扩展已安装。").starts_with("C:/Code.exe · Connection"));
    }

    #[test]
    fn notice_renders_all_languages_and_entries_are_sorted() {
        assert!(ENTRIES.windows(2).all(|w| w[0].0 < w[1].0), "ENTRIES must stay sorted for binary_search");
        let saved = Notice::key("proxy.saved", &[]);
        assert!(saved.render(1).contains("saved"));
        assert!(saved.render(2).contains("保存"));
        let disk = Notice::raw("注册目录：C:\\Test\n发行版已停止，启动后可读取 Linux 磁盘用量。");
        assert!(disk.render(1).contains("Start the distribution"));
        assert!(disk.render(2).contains("起動"));
        let ssh = Notice::raw("SSH 服务 ssh.service：inactive；SSH 套接字正在监听\n监听信息暂不可用：details");
        assert!(ssh.render(1).contains("Listener details unavailable: details"));
    }

    #[test]
    fn translates_proxy_and_backup_diagnostics() {
        assert_eq!(render_notice(1, "连接成功 · 自定义代理 · HTTP 200 · 耗时 0.1 秒"), "Connected · Custom proxy · HTTP 200 · 0.1 s");
        assert!(render_notice(2, "无法提交备份，请确认目标文件不存在：X").ends_with("：X"));
    }

    #[test]
    fn task_results_keep_original_paths_and_names() {
        let backup = r"备份已保存：D:\备份（旧）\Linux.tar.gz（2.00 GiB · 压缩率 42%）";
        assert_eq!(render_notice(1, backup), r"Backup saved: D:\备份（旧）\Linux.tar.gz (2.00 GiB · compression ratio 42%)");
        assert_eq!(render_notice(0, backup), backup);
        let restore = "「开发环境」已作为 WSL 2 新发行版注册，并已通过启动校验。";
        assert_eq!(render_notice(1, restore), "Registered “开发环境” as a new WSL 2 distribution and verified startup.");
        assert!(render_notice(2, restore).starts_with("「开发环境」を"));
    }

    #[test]
    fn notice_translates_wsl_heading_and_preserves_diagnostics() {
        let input = "正在显示本机登记的发行版，实时状态不可用。\nWSL 命令失败（-1）\n拒绝访问。\nWsl/E_ACCESSDENIED";
        let english = render_notice(1, input);
        assert!(english.starts_with("Showing registered distributions."));
        assert!(english.ends_with("WSL command failed (-1)\n拒绝访问。\nWsl/E_ACCESSDENIED"));
        assert_eq!(render_notice(0, input), input);
        assert_eq!(render_notice(2, "正在复制 VHDX 磁盘"), "VHDX ディスクをコピーしています");
        assert_eq!(render_notice(1, "D:\\备份\\ubuntu.tar"), "D:\\备份\\ubuntu.tar");
    }


    // Tests call `render` with an explicit language so they never race on the
    // process-wide setting that the running application mutates.

    #[test]
    fn renders_each_language_from_the_same_id() {
        assert_eq!(render(0, "manage.working", &[]), "正在处理，请等待…");
        assert_eq!(render(1, "manage.working", &[]), "Working, please wait…");
        assert_eq!(render(2, "manage.working", &[]), "処理中です。お待ちください…");
    }

    #[test]
    fn substitutes_named_placeholders() {
        assert_eq!(
            render(0, "catalog.installing", &[("name", "Debian")]),
            "正在安装「Debian」…"
        );
        assert_eq!(
            render(1, "catalog.installing", &[("name", "Debian")]),
            "Installing “Debian”…"
        );
    }

    #[test]
    fn substitutes_several_placeholders_independently() {
        assert_eq!(
            render(1, "probe.recognized", &[("target", "Ubuntu"), ("name", "Ubuntu 24.04")]),
            "Identified “Ubuntu”: Ubuntu 24.04"
        );
    }

    #[test]
    fn unknown_id_is_returned_unchanged() {
        // A missing entry must be visible rather than empty.
        assert_eq!(render(0, "no.such.message", &[]), "no.such.message");
    }

    #[test]
    fn out_of_range_language_falls_back_to_chinese() {
        set_language(9);
        assert_eq!(language_index(), 0);
        assert_eq!(render(9, "mcp.copied", &[]), "配置已复制到剪贴板。");
    }

    #[test]
    fn localises_task_titles_and_advice() {
        assert_eq!(render(1, "kind.backup", &[]), "Back up distribution");
        assert_eq!(render(1, "kind.migrate", &[]), "Migrate WSL 1");
        assert!(render(1, "task.advice_disk", &[]).contains("Resources and backups"));
        assert_eq!(render(2, "kind.backup", &[]), "ディストリビューションをバックアップ");
        assert!(render(2, "task.advice_disk", &[]).contains("リソースとバックアップ"));
    }

    #[test]
    fn localises_log_summary_fields() {
        let args = [
            ("level", "INFO"), ("size", "8"), ("last", "2026-12-03"), ("next", "2026-12-06"),
        ];
        let zh = render(0, "logs.summary_detail", &args);
        assert!(zh.contains("单文件上限 8 MiB"), "{zh}");
        assert!(zh.contains("2026-12-03"), "{zh}");
        let en = render(1, "logs.summary_detail", &args);
        assert!(en.contains("8 MiB per file"), "{en}");
        assert!(en.contains("2026-12-06"), "{en}");
    }

    #[test]
    fn localises_task_verification_evidence() {
        let text = render(1, "task.registered", &[("name", "Ubuntu"), ("version", "WSL 2")]);
        assert_eq!(text, "“Ubuntu” is registered (WSL 2).");
        let file = render(1, "task.target_file", &[("path", r"D:\b.tar"), ("size", "7")]);
        assert!(file.contains(r"D:\b.tar") && file.contains("7 bytes"), "{file}");
    }
}
