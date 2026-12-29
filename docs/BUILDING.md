# 从源码构建 DeskCal 中文版

## 环境

- Windows 10 或 Windows 11 x64，已安装 Microsoft Edge WebView2。
- Node.js 22.12 或更高版本。锁文件中的 Vite 也支持 Node.js 20.19 及以上的 20.x 版本。
- Rust 稳定版，目标为 `x86_64-pc-windows-msvc`。安装 Visual Studio Build Tools 的「使用 C++ 的桌面开发」工作负载和 Windows SDK。

[Tauri 的 Windows 构建环境说明](https://v2.tauri.app/start/prerequisites/)

## 开发与测试

在仓库根目录打开 PowerShell。

```powershell
npm.cmd ci
npm.cmd run dev
```

`npm.cmd run dev` 使用模拟数据在浏览器预览界面。需要启动桌面应用时，使用 `npm.cmd run tauri -- dev`。

```powershell
npm.cmd run build
cargo test --locked --lib --manifest-path src-tauri/Cargo.toml
```

## 本地 CLI

CLI 使用当前 Windows 用户下正在运行的同版本 DeskCal 桌面进程。它通过本地命名管道调用
桌面端已经连接的日历，查询和写入使用与桌面相同的账号权限。桌面应用在托盘运行时也可以使用。受限沙盒需要允许 CLI 访问当前用户的 Windows 命名管道。
下列两个命令组分别构建前端、桌面程序和 CLI。打包桌面端时可沿用下文的 NSIS 流程。

```powershell
npm.cmd ci
npm.cmd run build
cargo build --locked --release --features tauri/custom-protocol --manifest-path src-tauri/Cargo.toml --bin deskcal --bin deskcal-cli
```

产物位于 `src-tauri/target/release/`。启动该目录里的 `deskcal.exe`，独立运行
`deskcal-cli.exe`。使用 NSIS 安装包时，可以将同版本的 `deskcal-cli.exe` 单独提供给调用方。

```powershell
.\deskcal-cli.exe calendars list
.\deskcal-cli.exe events list --from 2026-12-01 --to 2027-01-01
.\deskcal-cli.exe events list --from 2026-12-01 --to 2027-01-01 --calendar '从 calendars list 复制的 calendarId'
.\deskcal-cli.exe events create --input new-event.json
.\deskcal-cli.exe events update --input event-changes.json
```

新建输入文件使用 UTF-8。全天日程使用日期，`end` 为不包含的结束日期。定时日程使用带时区的
RFC 3339 时间。查询的 `--to` 也不包含指定日。

```json
{
  "calendarId": "替换为测试日历的 calendarId",
  "title": "CLI 测试日程",
  "start": "2026-12-30T10:00:00+08:00",
  "end": "2026-12-30T10:30:00+08:00",
  "location": "测试地点",
  "reminders": [10]
}
```

修改使用查询或新建返回的 `eventId`。例如只改时间时，地点、备注和提醒无需写入输入文件。
通过空字符串清空地点或备注。

```json
{
  "calendarId": "替换为测试日历的 calendarId",
  "eventId": "替换为目标日程的 eventId",
  "changes": {
    "start": "2026-12-30T11:00:00+08:00",
    "end": "2026-12-30T11:30:00+08:00"
  }
}
```

调用方可按参数数组启动进程。使用 `--input -` 时，将完整 JSON 作为 UTF-8 标准输入发送，再关闭
标准输入。PowerShell 中可直接使用 UTF-8 文件作为写入输入。除 `--help` 和 `--version` 外，
标准输出为单个版本化 JSON 对象，使用 JSON Unicode 转义兼容 Windows 终端代码页，包含
`version`、`ok` 和 `result` 或 `error`。退出码为 0（成功）、1（操作被拒绝或查询失败）、
2（参数无效）、3（无法连接桌面客户端）、4（写入状态未知，先查询再决定是否重试）。
查询的 `complete: false` 表示部分日历读取失败，并附有 `unavailableProviders`。

写入成功返回 `writeStatus: "confirmed"`。可见日历的变更会直接发给桌面
（`desktopStatus: "notified"`）。隐藏日历返回 `calendar_hidden`。云端确认后若无法生成
即时更新，结果返回 `pending`，桌面将重新同步。CLI 支持新建和修改有写权限的单次日程，
iCal 订阅和重复日程可查询。

## 打包

公开版使用各自的 Google OAuth 客户端。在构建公开安装包前，确认仓库根目录和 `src-tauri` 目录均无含凭据的 `.env`，构建进程未设置 `DESKCAL_GOOGLE_CLIENT_ID` 或 `DESKCAL_GOOGLE_CLIENT_SECRET`。该项目会把这些值嵌进主程序。

发布时可在同一个 PowerShell 窗口设置下面的路径映射，移除 Rust 产物中的本机源码和依赖缓存绝对路径。编译后仍应解包检查实际发布的主程序。

```powershell
$repoPath = (Get-Location).Path
$cargoPath = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$pathFlags = @(
    '--remap-path-prefix'
    "$repoPath=/deskcal"
    '--remap-path-prefix'
    "$($repoPath.Replace('\', '/'))=/deskcal"
    '--remap-path-prefix'
    "$cargoPath=/cargo"
    '--remap-path-prefix'
    "$($cargoPath.Replace('\', '/'))=/cargo"
)
$env:CARGO_ENCODED_RUSTFLAGS = $pathFlags -join [char]31
```

[Cargo 环境变量](https://doc.rust-lang.org/cargo/reference/environment-variables.html) · [Rust 路径映射](https://doc.rust-lang.org/rustc/remap-source-paths.html)

```powershell
npm.cmd ci
npm.cmd run tauri -- build --target x86_64-pc-windows-msvc --bundles nsis --no-sign --ci -- --locked
```

安装包生成在 `src-tauri/target/x86_64-pc-windows-msvc/release/bundle/nsis/`。Tauri 首次打包会获取 NSIS 和配套组件。中文版的 NSIS 模板位于 `src-tauri/nsis/`，用于设置新安装的默认目录 `%LOCALAPPDATA%\Deskcal-zh`。

GitHub Actions 的 CI 流程用于检查前端和 Rust 构建。发布安装包时，手动创建 GitHub Release 并附上安装包、SHA-256 和原 [LICENSE](../LICENSE) 中的版权及许可声明。
