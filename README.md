# Monix

一个用 Rust + Slint 写的 Windows 桌面监控小工具。

它常驻桌面右下角，显示常用系统信息，支持右键菜单、托盘菜单、磁盘监控、自启动、鼠标穿透、阻止休眠、关闭显示器、重启资源管理器、内存清理。


## 界面


<p align="center">
  <img src="./docs/light1.png" width="24%" align="top" />
  <img src="./docs/light2.png" width="24%" align="top" />
  <img src="./docs/dark1.png" width="24%" align="top" />
  <img src="./docs/dark2.png" width="24%" align="top" />
</p>

## 特点

- 无其他运行时依赖
- 无需安装服务
- 无需联网
- 无显卡也可以运行
- 默认支持托盘
- 单文件运行

## 功能：

- 主题切换
- 显示项开关
- 磁盘监控选择
- 窗口置顶
- 贴边吸附
- 窗口透明度
- 开机自启
- 鼠标穿透
- 阻止休眠
- 关闭显示器
- 重启资源管理器
- 清理内存
- 修改 MAC 地址
- 修改 Route
- 端口转发

## 运行

直接运行：

```bash
cargo run
```

正常模式下，MAC 地址、路由、端口转发和 About 都是同一个进程中的 Slint 窗口，共用 UI 事件循环。重复打开复用已有窗口，关闭子窗口不退出主程序，切换主题立即更新所有已创建的窗口。

四个页面跨不同缩放比例的屏幕时，Win32 DPI 回调保留系统建议的位置和尺寸；Slint 继续处理字体与布局缩放，避免窗口在屏幕边界反复缩放。

打开页面和查询数据不请求管理员权限。修改网络设置时，临时启动管理员命令，完成后退出；主程序和页面始终保持原来的进程和权限。取消 UAC 或命令失败时，原页面显示错误，不会重启软件。编辑一条端口转发只请求一次授权。

单页调试保留 `--page`，不显示主窗口和托盘：

```bash
cargo run -- --page mac
cargo run -- --page route
cargo run -- --page port
cargo run -- --page about
```

## 代码结构

- `crates/core/`：共享通信协议、内存条信息、线程调度、PawnIO 路径和差分还原。
- `crates/service/`：服务端、FPS、硬件采集；库供便携版调用，二进制供独立部署。
- `crates/packer/`：差分打包及验证工具。
- `crates/app/src/main.rs`：解析启动参数、选择页面、运行 UI 事件循环和处理启动失败。
- `crates/app/src/ui.rs`：页面缓存、主题同步和业务数据到页面数据的转换。
- `crates/app/src/view/`：各页面的事件和数据展示。
- `crates/app/src/base/logic/`：按 `network`、`route`、`port_proxy` 分类的查询、修改及参数校验，`logic.rs` 统一导出。
- `crates/app/src/base/win32/window.rs`：窗口创建钩子、App 任务栏保护、页面跨屏 DPI 修补、定位和菜单配色。
- `crates/app/src/base/win32/system.rs`：电源、内存清理、资源管理器和开机自启。
- `crates/app/src/base/win32/command.rs`：PowerShell 查询命令和按次请求 UAC 的修改命令，`win32.rs` 统一导出。
- `crates/app/src/base/tools.rs`：SVG 转 ICO 等通用工具。

页面调用 `logic` 处理业务，通过 `win32` 操作系统窗口；业务层不直接操作页面。

## 构建

```bash
cargo pack
```

发布文件为 `target/dist/monix-rs.exe`。调试打包使用 `cargo pack-debug`，输出为 `target/debug/delta-probe/monix-rs.exe`。
便携版不写配置和日志，右键选择「安装应用」可在当前目录或指定目录展开程序、服务和资源，保留当前设置。普通 `cargo run` 是开发版，不含差分安装包。

## 环境变量

### `SLINT_BACKEND`

这个项目只实际用到两种方式：

- `winit-femtovg`
- `winit-software`

默认情况下，不需要设置 `SLINT_BACKEND`。程序会先走 `winit-femtovg`。

如果 `winit-femtovg` 启动失败，程序会自动重新拉起自己，并切换到：`winit-software`



也可以手动指定 `SLINT_BACKEND`：

```bash
SLINT_BACKEND=winit-femtovg cargo run

SLINT_BACKEND=winit-software cargo run
```

`winit-software` 使用软件渲染，不依赖显卡。没有 GPU，或者显卡驱动有问题时，也可以运行。

### `RUST_LOG`

用来控制日志等级。

支持这些值：

- `trace`
- `debug`
- `info`
- `warn`
- `error`

默认规则：

- 开发模式默认 `trace`
- Release 默认 `error`

示例：

```bash
RUST_LOG=trace cargo run
```


日志会同时输出到控制台和 `monix.log`。
