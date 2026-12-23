<div align="center">

<img src="TextGO.png" alt="logo" height="150">

<h1>TextGO</h1>

<p><strong>全能文本处理工具</strong></p>

[![GitHub Release](https://img.shields.io/github/v/release/C5H12O5/TextGO?label=Release&color=blue&style=flat)](https://github.com/C5H12O5/TextGO/releases)
[![GitHub Stars](https://img.shields.io/github/stars/C5H12O5/TextGO?logo=github&label=Stars&style=flat&color=yellow)](https://github.com/C5H12O5/TextGO/stargazers)
![GitHub Downloads](https://img.shields.io/github/downloads/C5H12O5/TextGO/total?logo=github&label=Downloads&style=flat&color=green)
[![GPLv3 License](https://img.shields.io/badge/License-GPLv3-BD0000.svg?style=flat)](LICENSE)
[![Tauri Version](https://img.shields.io/badge/Tauri-v2.12.5-24C8D8.svg?style=flat&logo=tauri)](https://tauri.app/)
[![Svelte Version](https://img.shields.io/badge/Svelte-v5.57.3-FF3E00.svg?style=flat&logo=svelte)](https://svelte.dev/)
![macOS](https://img.shields.io/badge/macOS-333333.svg?style=flat&logo=apple)
![Windows](https://img.shields.io/badge/Windows-0078D4.svg?style=flat&logo=data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHdpZHRoPSIyNTYiIGhlaWdodD0iMjU2IiB2aWV3Qm94PSIwIDAgMjU2IDI1NiI+Cgk8cGF0aCBmaWxsPSIjZmZmIiBkPSJNMTA0IDE0NHY1MS42NGE4IDggMCAwIDEtOCA4YTguNSA4LjUgMCAwIDEtMS40My0uMTNsLTY0LTExLjY0QTggOCAwIDAgMSAyNCAxODR2LTQwYTggOCAwIDAgMSA4LThoNjRhOCA4IDAgMCAxIDggOG0tMi44Ny04OS43OGE4IDggMCAwIDAtNi41Ni0xLjczbC02NCAxMS42NEE4IDggMCAwIDAgMjQgNzJ2NDBhOCA4IDAgMCAwIDggOGg2NGE4IDggMCAwIDAgOC04VjYwLjM2YTggOCAwIDAgMC0yLjg3LTYuMTRNMjA4IDEzNmgtODBhOCA4IDAgMCAwLTggOHY1Ny40NWE4IDggMCAwIDAgNi41NyA3Ljg4bDgwIDE0LjU0YTcuNiA3LjYgMCAwIDAgMS40My4xM2E4IDggMCAwIDAgOC04di03MmE4IDggMCAwIDAtOC04bTUuMTMtMTAyLjE0YTggOCAwIDAgMC02LjU2LTEuNzNsLTgwIDE0LjU1YTggOCAwIDAgMC02LjU3IDcuODdWMTEyYTggOCAwIDAgMCA4IDhoODBhOCA4IDAgMCAwIDgtOFY0MGE4IDggMCAwIDAtMi44Ny02LjE0IiBzdHJva2Utd2lkdGg9IjYuNSIgc3Ryb2tlPSIjZmZmIiAvPgo8L3N2Zz4=)

📖 简体中文 / [English](README.md)

_TextGO 是一款跨平台文本处理工具，可识别文本类型并执行自定义动作。_

</div>

| <img align="center" src="screenshots/toolbar_mode.zh-CN.gif" /> | <img align="center" src="screenshots/quiet_mode.zh-CN.gif" /> |
| --------------------------------------------------------------- | ------------------------------------------------------------- |

## ✨ 核心特性

- **快捷触发**：可通过键盘快捷键、鼠标双击、拖拽选中等方式触发，每种方式独立配置规则
- **灵活模式**：支持立即执行或工具栏交互两大模式，自由切换应对不同场景
- **截图识字**：框选屏幕区域，在本地识别其中的文字，并像选中文本一样处理
- **个性外观**：支持自定义工具栏图标，并可分别自定义浅色和深色主题
- **开箱即用**：内置丰富的文本类型和处理动作，简单配置后即可使用
- **支持扩展**：支持通过正则表达式、机器学习模型、脚本或接入本地/在线 AI 等方式扩展能力

| <img align="center" src="screenshots/new_rule.zh-CN.png" /> | <img align="center" src="screenshots/model_providers.zh-CN.png" /> | <img align="center" src="screenshots/update_script.zh-CN.png" /> |
| ----------------------------------------------------------- | ------------------------------------------------------------------ | ---------------------------------------------------------------- |

## ⬇️ 使用说明

### 下载安装

从 [**GitHub Releases**](https://github.com/C5H12O5/TextGO/releases) 下载对应平台的安装包，并按照说明安装。

### 权限设置

TextGO 在 macOS 上需要开启“辅助功能”权限，才能读取选中文本和模拟键盘输入。

**设置步骤**：

1. 打开“系统设置”>“隐私与安全性”>“辅助功能”
2. 找到 TextGO 并启用
3. 如未出现，点击“+”按钮手动添加 TextGO

> [!TIP]
> 应用首次使用时，系统会自动提示授权。

### 截图识字

图片、视频和扫描文档等无法直接选中的文字，可以用截图识字来处理。识别在本地完成，可使用系统自带的 OCR 引擎或内置的 PaddleOCR。

1. 点击 macOS 菜单栏或 Windows 系统托盘中的 TextGO 图标，选择“管理快捷键”
2. 点击“注册快捷键”，选择“截图识字”，录入键盘快捷键
3. 按下快捷键，拖拽框选屏幕区域

点击快捷键旁的模式标签，可在两种模式之间切换：

- **贴图模式**（默认）：将截图贴在屏幕上，可选中其中的文字、标注截图，或从工具栏中选择动作
- **快速模式**：立即执行第一个匹配的动作，无匹配时复制文字

> [!IMPORTANT]
> 在 macOS 上，截图识字还需要开启“屏幕录制”权限。请在“系统设置”>“隐私与安全性”>“录屏与系统录音”（macOS 14 及更早版本中名为“屏幕录制”）中启用 TextGO，然后重启应用。

更多说明请参阅[截图识字教程](https://textgo.xylitol.top/zh-CN/guide/screenshot-ocr)。

### 获取扩展

前往官方网站的[**扩展页面**](https://textgo.xylitol.top/zh-CN/extensions)，浏览并安装扩展：

| <img align="center" src="screenshots/scripts.zh-CN.png" /> | <img align="center" src="screenshots/websites.zh-CN.png" /> |
| ---------------------------------------------------------- | ----------------------------------------------------------- |

### 常见问题

<details>
<summary>1. macOS 提示“App 已损坏，无法打开”。</summary>

<br>

_在终端运行以下命令：_

```bash
sudo xattr -r -d com.apple.quarantine /Applications/TextGO.app
```

</details>

<details>
<summary>2. macOS 提示“Apple 无法检查 App 是否包含恶意软件”。</summary>

<br>

_按以下步骤操作：_

1. 打开“系统设置”>“隐私与安全性”
2. 在“安全性”部分找到被阻止的应用
3. 点击“仍要打开”
4. 输入登录密码并确认

</details>

<details>
<summary>3. TextGO 更新后，macOS 辅助功能权限失效。</summary>

<br>

TextGO 是未签名应用，macOS 会将辅助功能权限与当前二进制文件绑定。应用更新后，二进制文件的身份发生变化，原有权限随之失效，即使系统设置中仍显示为已启用。

_重新授权：_

1. 打开“系统设置”>“隐私与安全性”>“辅助功能”
2. 选中 TextGO，点击“−”按钮将其移除
3. 点击“+”按钮重新添加 TextGO
4. 重启应用

</details>

> [!NOTE]
> 详细用法请参阅[用户指南](https://textgo.xylitol.top/zh-CN/guide/getting-started)。

## 🛠️ 开发指南

1. 按照 [Tauri 官方文档](https://v2.tauri.app/start/prerequisites/) 安装 Rust 和 Node.js，并使用 [pnpm](https://pnpm.io/) 作为包管理器
2. 克隆项目并安装依赖：
   ```bash
   git clone https://github.com/C5H12O5/TextGO.git
   cd TextGO
   pnpm install
   ```
3. 运行开发环境：

   ```bash
   pnpm tauri dev

   # 类 Unix 系统下启用调试日志
   RUST_LOG=debug pnpm tauri dev

   # Windows PowerShell 下启用调试日志
   $env:RUST_LOG="debug"; pnpm tauri dev
   ```

4. 构建安装包：
   ```bash
   pnpm tauri build
   ```

## 🎉 特别鸣谢

本项目基于众多优秀的开源项目构建，感谢这些项目的开发者和贡献者。

第三方依赖及其开源协议详见 [LICENSES.md](LICENSES.md)。

## 📄 开源协议

本项目采用 [GPLv3](LICENSE) 开源协议。
