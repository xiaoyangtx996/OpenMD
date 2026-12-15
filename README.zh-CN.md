# OpenMD

[English](README.md) | [简体中文](README.zh-CN.md)

> **状态（2026-12-15）：停止继续开发。**  
> 不再造轮子：日常 Markdown 写作直接用现成编辑器（如 [Inkora](https://inkora.yomahub.com/)、[Winc](https://github.com/DEEIX-AI/Winc)、Typora 等）。  
> 本仓库保留作历史存档，不再优化、不再跟进 UI/功能。本地工作副本已删除；需要代码或 Release 请从 GitHub 拉取。

**一个用 Rust 写的、向 Typora 对齐的快速 Markdown 编辑器——只打开
`.md` 文件、所见即所得地编辑，除此之外什么都不做。**

OpenMD 把 Typora 的 live editing 体验重建成原生 Rust 应用：光标所在
的块显示 Markdown 源码，其余部分显示渲染结果。和 Typora 一样，它
只是一个打开和编辑 Markdown 文件的工具——没有 Git、没有终端、没有
LSP、没有 Vim 模式、没有 IDE 功能。目标是功能对齐 Typora，同时
性能胜过它：冷启动更快、内存更低、大文件打开更快、输入延迟更低。
**当前版本 v1.0.0**——本仓库首个正式版本。交付形态是单个自包含二进制。

![OpenMD](image/Logo.png)

## 下载与安装

到 [GitHub Releases](https://github.com/xiaoyangtx996/OpenMD/releases)
下载最新版。

### Windows x86_64

下载 `openmd-<version>-windows-x86_64.zip`，解压后运行
`openmd.exe`（也可放到 `PATH`）。

### Linux x86_64

每个 Linux release 附三个内容相同的包：

- `openmd-<version>-linux-x86_64.tar.xz`（或 `.tar.gz`）——解压后
  用户级安装，无需 sudo：

  ```sh
  tar -xJf openmd-<version>-linux-x86_64.tar.xz
  cd openmd-<version>-linux-x86_64
  install -Dm755 openmd ~/.local/bin/openmd
  install -Dm644 packaging/openmd.desktop ~/.local/share/applications/openmd.desktop
  install -Dm644 packaging/openmd.svg     ~/.local/share/icons/hicolor/scalable/apps/openmd.svg
  install -Dm644 packaging/openmd.png     ~/.local/share/icons/hicolor/256x256/apps/openmd.png
  ```

- `openmd_<version>_amd64.deb`——Debian/Ubuntu 用：

  ```sh
  sudo apt install ./openmd_<version>_amd64.deb
  ```

**系统要求：** glibc ≥ 2.35（Ubuntu 22.04+、Debian 12+、Fedora 36+、
Arch），X11 或 Wayland 桌面 + OpenGL；X11 下 GUI 窗口还需要
`libxkbcommon-x11`（.deb 会自动拉取）。拼写检查会用系统
`libhunspell`（有则启用，没有其余功能不受影响）。完整说明、卸载
步骤与故障排查见 [`packaging/INSTALL.md`](packaging/INSTALL.md)；
更新与设为默认 Markdown 编辑器见
[`packaging/UPDATE.md`](packaging/UPDATE.md)（`openmd --check-update`
手动查更新，不会擅自联网）。

macOS 包尚未发布，见[已知缺口](#已知缺口)。

## 功能

- **Live editing**——点击渲染块就地编辑其 Markdown 源码，失焦或回车
  提交重渲染。Preview / Source（`Ctrl+/`，带行号与源码着色）/ Split
  三种视图，专注模式（F8）、打字机模式（F9）、选中文字浮动格式工具栏，
  右键菜单含 Format / Paragraph / Insert 子菜单，菜单支持键盘导航
  （Alt 助记、F10）。
- **跨块拖选**——预览/live 模式跨块拖选文本（高亮连续、边缘自动
  滚动），双击拖按词、三击拖按块，Shift+方向跨块扩展，打字覆盖/
  剪切/撤销；Ctrl+C 复制富文本，Ctrl+Shift+C 复制 Markdown 源码。
- **Markdown 全套**——标题、列表、任务列表、表格、引用、围栏代码块
  （语法高亮）、脚注、定义列表、YAML/TOML front matter、`[toc]`、
  行内 HTML 子集、600+ Emoji 短码。可打开 UTF-8、GBK/GB18030、
  UTF-16 文件并按原编码保存。
- **数学公式**（扩展，新装默认开启）——行内 `$...$` /
  `\(...\)` 与块级 `$$...$$` / `\[...\]`，自研 TeX 子集引擎排版
  （分数、根号、矩阵、align/gathered/multline、宏、`\ce` 等）；
  HTML 导出为 MathML，PDF 真排版。不支持的写法回退显示原文，不画错。
- **图表**（扩展）——23 种 Mermaid 图（flowchart、sequence、gantt、
  pie、class、state、ER、gitGraph、mindmap、journey、radar、
  treemap、quadrant、xychart、sankey、timeline、C4、block、packet、
  architecture、kanban、requirement、venn），另支持 flowchart.js
  与 js-sequence 语法，原生矢量绘制，导出为 SVG。
- **Callout 与行内扩展**——GitHub/Obsidian 式 `> [!NOTE]` Callout、
  下标/上标/高亮、下划线，各自有设置开关。
- **表格**——行列选择器插入，工具条与右键菜单增删/移动行列，列宽与
  行列拖拽重排，对齐标记保留。
- **图片全流程**——拖拽与剪贴板粘贴插入，相对路径与复制到指定文件夹
  （`typora-copy-images-to`、`typora-root-url`），远程 `http(s)` /
  `data:` 图片带磁盘缓存，SVG/GIF/WebP，角落拖拽缩放把 `{width=N}`
  写回源码，可选 PicGo/自定义图床上传。
- **文件与窗口**——侧边栏文件树 + 大纲 + 文件夹内全文搜索，快速打开
  （`Ctrl+P`，模糊匹配、遵守 `.gitignore`），最近文件，重开已关闭
  （`Ctrl+Shift+T`），多窗口（一窗一文档），会话恢复，窗口几何与侧栏
  状态跨启动恢复，自动保存与草稿恢复（含未命名文档；打开的文件被
  外部删除时唯一副本保留为草稿不丢失）。
- **查找/替换**——大小写开关、Preview 高亮；状态栏字数/字符/行数/
  阅读时间。
- **复制/粘贴语义**——`Ctrl+C` 复制富文本，`Ctrl+Alt+C` 复制 HTML，
  `Ctrl+Shift+C` 复制 Markdown；粘贴 HTML 自动转 Markdown（智能
  粘贴），`Ctrl+Shift+V` 粘贴纯文本。
- **拼写检查**——Hunspell 内核，内置 en_US，自动发现系统词典，
  设置里可下载 40+ 语言词典（内置 HTTPS 下载，无需外部工具）；
  建议词、加入词典、忽略列表跨会话持久化。
- **主题**——5 个内置：**Github**、**Night**、**Sepia**、**Slate**、
  **Forest**；另支持 `~/.config/openmd/themes/` 下的 CSS 式 token
  用户主题（连字符 token、`rgb()`/`hsl()`/`var()`、alpha 与命名色，
  内容宽度/字号/行高/字体/代码主题 token），保存即热重载。
- **三语界面**——English、简体中文、繁體中文，设置里即时切换；
  默认跟随系统 locale。
- **自定义快捷键**——Typora 式 `conf.user.json`（下表为默认绑定）。
- **导出**——HTML（单文件、带主题、可选内嵌图片）、PDF（公式排版、
  矢量图表、子集字体嵌入、书签、纸张设置）、PNG、打印；装有
  [Pandoc](https://pandoc.org) ≥ 2.0 时可导出 docx / odt / rtf /
  epub / LaTeX / MediaWiki，并可从 docx、tex、rst、org、wiki、
  textile、opml、epub 导入。
- **无头 CLI**——不开窗口导出，支持 stdin/stdout 管道：

  ```sh
  openmd --export-html out.html file.md
  openmd --export-pdf out.pdf --export-docx out.docx file.md
  cat file.md | openmd --export-html=- -
  openmd --help        # 全部选项
  ```

扩展开关（数学、图表、Callout 等）新装默认开启（老配置保持原设置）；在
设置 → Markdown 中开启。

## 快捷键

默认绑定按 Typora 快捷键清单。下表每一项都可在配置目录的
`conf.user.json` 里改绑（如 `{"focus_mode": "F7"}`；设置 → 高级可
创建与重新加载该文件）。macOS 上 `Ctrl` 读作 `Cmd`。

| 快捷键 | 动作 |
|---|---|
| `Ctrl+N` | 新建文档 |
| `Ctrl+Shift+N` | 新建窗口 |
| `Ctrl+Tab` | 下一个窗口 |
| `Ctrl+O` | 打开文件 |
| `Ctrl+P` | 快速打开 |
| `Ctrl+S` | 保存 |
| `Ctrl+Shift+S` | 另存为 |
| `Ctrl+,` | 设置 |
| `Ctrl+W` | 关闭文档 |
| `Ctrl+Shift+T` | 重开已关闭文档 |
| `Ctrl+Shift+F` | 文件夹内搜索 |
| `Ctrl+Z` | 撤销 |
| `Ctrl+Shift+Z` | 重做 |
| `Ctrl+Y` | 重做（备用） |
| `Ctrl+X` | 剪切 |
| `Ctrl+C` | 复制（富文本） |
| `Ctrl+V` | 粘贴（智能：HTML → Markdown） |
| `Ctrl+Alt+C` | 复制为 HTML |
| `Ctrl+Shift+C` | 复制为 Markdown |
| `Ctrl+F` | 查找 |
| `Ctrl+H` | 替换 |
| `Ctrl+A` | 全选 |
| `Ctrl+1` | 一级标题 |
| `Ctrl+2` | 二级标题 |
| `Ctrl+3` | 三级标题 |
| `Ctrl+4` | 四级标题 |
| `Ctrl+5` | 五级标题 |
| `Ctrl+6` | 六级标题 |
| `Ctrl+0` | 段落 |
| `Ctrl+T` | 插入表格 |
| `Ctrl+Enter` | 在下方插入表格行 |
| `Ctrl+Shift+Backspace` | 删除表格行 |
| `Ctrl+Shift+K` | 插入代码块 |
| `Ctrl+Shift+M` | 插入数学块 |
| `Ctrl+Shift+Q` | 引用块 |
| `Ctrl+B` | 粗体 |
| `Ctrl+I` | 斜体 |
| <code>Ctrl+Shift+`</code> | 行内代码 |
| `Ctrl+K` | 插入链接 |
| `Ctrl+Shift+I` | 插入图片 |
| `Shift+Alt+5` | 删除线 |
| `Ctrl+U` | 下划线 |
| `Ctrl+\` | 清除格式 |
| `Ctrl+Shift+[` | 有序列表 |
| `Ctrl+Shift+]` | 无序列表 |
| `Ctrl+=` | 标题升一级 |
| `Ctrl+-` | 标题降一级 |
| `Ctrl+]` | 列表项缩进 |
| `Ctrl+[` | 列表项取消缩进 |
| `Ctrl+L` | 选中整行 |
| `Ctrl+D` | 选中单词 |
| `Ctrl+Shift+1` | 侧边栏：文件面板 |
| `Ctrl+Shift+2` | 侧边栏：大纲面板 |
| `Ctrl+Shift+3` | 侧边栏：搜索面板 |
| `Ctrl+Shift+L` | 开关侧边栏 |
| `Ctrl+/` | 开关源码模式 |
| `F8` | 专注模式 |
| `F9` | 打字机模式 |
| `F11` | 全屏 |
| `Ctrl+Shift+=` | 放大 |
| `Ctrl+Shift+-` | 缩小 |
| `Ctrl+Shift+0` | 重置缩放 |

## 性能

数字如实标注测量环境，不凑整、不夸大：

- **应用自身启动段约 12 ms。** 分段探针（`OPENMD_PROFILE_STARTUP=1`）
  实测：首帧前应用串行段空窗口约 12 ms、打开小文件约 15 ms；字体/
  配置/草稿准备在后台线程与图形初始化重叠。
- **软件渲染下首帧约 160–175 ms。** 我们的测量环境是 Xvfb + Mesa
  llvmpipe（无 GPU），其中 GL 上下文创建（约 146 ms）与软件
  present（约 84 ms）占大头，应用代码压不动。真机 GPU 估计首帧
  55–99 ms——这是估计，尚未在真机实测。
- **大文件**——5.0 MB / 21,122 行文档在同一软件渲染环境下首帧约
  0.3–0.6 s（虚拟化渲染，只排版可见块），而 Typora 1.14.9 拒绝
  渲染约 2 MB 以上文件。编辑提交走增量重解析（该文件约 6 ms，
  而非全文重解析）。
- **体积**——单个 strip 后二进制约 26 MB（v16 起 fat LTO，gzip
  约 13 MB），Typora 安装后约 405 MB。

细节与历史见 [`CHANGELOG.md`](CHANGELOG.md)。

## 已知缺口

OpenMD 已可日常使用，但还没做完。要点如下：

- macOS 包、`.msi` / `.dmg` 与代码签名未发布。macOS
  原生标签页明确不做（用多窗口代替）。
- 软件渲染下冷启动未进 100 ms 级（见性能一节）；真机 GPU 数字
  未验证。
- 复杂文字 shaping 是最小实现（阿拉伯连写、简化 bidi）；GSUB
  合字、嵌套 bidi、泰语组合符需真 shaper。Emoji ZWJ 序列在 GUI
  里拆分渲染。
- 部分图表类型是近似实现（C4/block 容器、architecture 边、venn
  语法）；跨块选区键盘扩展需先有文档选区，RTL/Indic 偏移为近似映射。
- Pandoc 往返在 JSON/合成层测试；各格式的真 Pandoc 验证不完整。

## 从源码构建

```sh
export PATH="$HOME/.cargo/bin:$PATH"   # 若 cargo 还不在 PATH
cargo build --release -p openmd-app
./target/release/openmd [文件或文件夹]
cargo test --workspace
```

Linux 上只需 Rust 工具链 + C 编译器；不需要 libhunspell 头文件
（拼写检查运行时 dlopen）。若本机 `libhunspell.so` 在非标准目录且
链接找不到，给构建命令加
`LIBRARY_PATH=<libhunspell.so 所在目录>`。在自己机器上构建会链接
本机 glibc，这也是在低于 release 下限（glibc < 2.35）的发行版上
运行 OpenMD 的办法。

Release 包用 `packaging/build-tar.sh <binary> <version> [outdir]`
打（`.tar.gz` + `.tar.xz`），`.deb` 用 `packaging/build-deb.sh`。
参与贡献见 [`CONTRIBUTING.md`](CONTRIBUTING.md)。

## 项目说明

[Winc](https://github.com/DEEIX-AI/Winc) 只作两点参照：选 Rust 作为
实现语言，以及性能标杆（启动快、打开快、无输入延迟）。它不是功能
或架构参照——OpenMD 不复制 Winc 的任何功能，数学/图表功能按
Typora 的行为自研实现。Winc 是 GPL-3.0；OpenMD 是 MIT，不含任何
Winc 代码。同样，OpenMD 不使用 Typora 的 CSS、主题、图标或任何
资源；主题与界面均为自研。

版本历史见 [`CHANGELOG.md`](CHANGELOG.md)。

## 许可证

MIT——见 [`LICENSE`](LICENSE)。
