# DeskCal-zh Agent 使用说明

## 找到 CLI

- 从本文件所在的 `source/` 目录出发，优先使用 `../deskcal-with-cli/deskcal-cli.exe`。若便携包解压在别处，使用与当前运行的 `deskcal.exe` 同目录的 `deskcal-cli.exe`。
- 自行构建时，CLI 位于 `src-tauri/target/release/deskcal-cli.exe`。便携包在项目的 `release/` 目录，构建方式见 [本地 CLI](docs/BUILDING.md#本地-cli)。

## 确认桌面连接

以同一 Windows 用户运行支持 CLI 的 DeskCal 桌面端和 CLI。DeskCal 在托盘运行时也可以调用。受限沙盒需要允许访问当前用户的 Windows 命名管道。

在源码根目录运行以下 PowerShell 命令。若实际解压位置不同，替换第一行的路径。

```powershell
$cli = (Resolve-Path -LiteralPath '..\deskcal-with-cli\deskcal-cli.exe').Path
& $cli calendars list
```

退出码为 `0` 且输出 JSON 的 `ok` 为 `true` 时，连接和日历列表查询均已通过。用返回的 `calendarId` 选择日历，用 `canEdit` 确认是否可写。若返回 `DESKTOP_UNAVAILABLE`，检查支持 CLI 的桌面版本是否在当前账户下运行，以及调用环境是否允许访问命名管道。

## 查询、新建和修改

| 操作 | 命令 | 调用要点 |
| --- | --- | --- |
| 查询 | `& $cli events list --from 2026-12-01 --to 2027-01-01 --calendar $calendarId` | 先将 `$calendarId` 设为日历列表返回的 ID，再按任务替换日期。结束日期不包含在查询范围内。 |
| 新建 | `& $cli events create --input new-event.json` | 在 UTF-8 JSON 文件中填写目标 `calendarId`、`title`、`start` 和 `end`。成功后记录返回的 `eventId`。 |
| 修改 | `& $cli events update --input event-changes.json` | 查询并确认目标，再将 `calendarId`、`eventId` 和需要修改的字段写入 JSON。修改字段放在 `changes` 内。 |

写入前确认日历和目标与用户要求一致。写入后检查 `writeStatus`，并用查询回查结果。`desktopStatus: "notified"` 表示已向桌面发送刷新通知。遇到 `WRITE_STATUS_UNKNOWN` 时先查日历确认结果，再决定是否重试。

完整参数、JSON 示例和退出码见 [本地 CLI 文档](docs/BUILDING.md#本地-cli)。
