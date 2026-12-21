//! First-run welcome / example document (v18).
//!
//! Shown once, only on a fresh install (no config file, no recent
//! files, nothing restored) — see `OpenMdApp::new_prepared`. It is
//! an ordinary untitled document: editing, saving or closing it
//! behaves like any other, and `config.welcome_shown` is persisted
//! as soon as it is presented so it never reappears. The text
//! follows the interface language and doubles as a quick tour of
//! the main Markdown features (which are all enabled by default
//! on a fresh install, so everything below renders as shown).

use crate::i18n::Lang;

/// The welcome document for `lang`.
pub fn welcome_document(lang: Lang) -> &'static str {
    match lang {
        Lang::En => WELCOME_EN,
        Lang::ZhCn => WELCOME_ZH_CN,
        Lang::ZhTw => WELCOME_ZH_TW,
        _ => WELCOME_EN,
    }
}

const WELCOME_EN: &str = "\
# Welcome to OpenMD

OpenMD is a Markdown editor: just start typing. Click any block to
edit its source, click away and it renders again. This document is
yours — edit it, save it, or close it; it will not appear again.

## The basics

- **Bold**, *italic*, ~~strikethrough~~, `inline code`, ==highlight==
- A [link](https://example.com) and a footnote[^1]
- Headings with `Ctrl+1` … `Ctrl+6`, body text with `Ctrl+0`

- [x] A finished task
- [ ] A task still to do

> [!NOTE]
> Callouts, math and diagrams are on by default. Every switch
> lives in Settings → Markdown.

## Table

| Feature | Shortcut |
| --- | --- |
| Open file | `Ctrl+O` |
| Quick open | `Ctrl+P` |
| Source mode | `Ctrl+/` |
| Outline | `Ctrl+Shift+1` |

## Math

Inline math $E = mc^2$, subscript H~2~O, superscript X^2^, and a
display formula:

$$
\\sum_{i=1}^{n} x_i = \\frac{n(n+1)}{2}
$$

## Diagram

```mermaid
flowchart LR
    A[Write] --> B{Looks right?}
    B -->|Yes| C[Save]
    B -->|No| A
```

## Code

```rust
fn main() {
    println!(\"hello, openmd\");
}
```

[^1]: Footnotes collect at the end of the document.
";

const WELCOME_ZH_CN: &str = "\
# 欢迎使用 OpenMD

OpenMD 是一个 Markdown 编辑器：直接开始打字即可。点击任意块
编辑它的源码，点到别处就重新渲染。这份文档是你的——可以改、
可以保存、也可以直接关掉，它不会再出现。

## 基本写法

- **粗体**、*斜体*、~~删除线~~、`行内代码`、==高亮==
- 一个[链接](https://example.com)和一个脚注[^1]
- `Ctrl+1` … `Ctrl+6` 设标题，`Ctrl+0` 回到正文

- [x] 已完成的事项
- [ ] 待办的事项

> [!NOTE]
> Callout、数学公式和图表默认开启，所有开关都在
> “设置 → Markdown”里。

## 表格

| 功能 | 快捷键 |
| --- | --- |
| 打开文件 | `Ctrl+O` |
| 快速打开 | `Ctrl+P` |
| 源码模式 | `Ctrl+/` |
| 大纲 | `Ctrl+Shift+1` |

## 数学公式

行内公式 $E = mc^2$，下标 H~2~O，上标 X^2^，以及块级公式：

$$
\\sum_{i=1}^{n} x_i = \\frac{n(n+1)}{2}
$$

## 图表

```mermaid
flowchart LR
    A[写作] --> B{满意吗？}
    B -->|是| C[保存]
    B -->|否| A
```

## 代码

```rust
fn main() {
    println!(\"hello, openmd\");
}
```

[^1]: 脚注会汇总在文档末尾。
";

const WELCOME_ZH_TW: &str = "\
# 歡迎使用 OpenMD

OpenMD 是一個 Markdown 編輯器：直接開始打字即可。點選任意區塊
編輯它的原始碼，點到別處就重新渲染。這份文件是你的——可以改、
可以儲存、也可以直接關掉，它不會再出現。

## 基本寫法

- **粗體**、*斜體*、~~刪除線~~、`行內程式碼`、==醒目提示==
- 一個[連結](https://example.com)和一個註腳[^1]
- `Ctrl+1` … `Ctrl+6` 設定標題，`Ctrl+0` 回到內文

- [x] 已完成的事項
- [ ] 待辦的事項

> [!NOTE]
> Callout、數學公式和圖表預設開啟，所有開關都在
> 「設定 → Markdown」裡。

## 表格

| 功能 | 快捷鍵 |
| --- | --- |
| 開啟檔案 | `Ctrl+O` |
| 快速開啟 | `Ctrl+P` |
| 原始碼模式 | `Ctrl+/` |
| 大綱 | `Ctrl+Shift+1` |

## 數學公式

行內公式 $E = mc^2$，下標 H~2~O，上標 X^2^，以及區塊公式：

$$
\\sum_{i=1}^{n} x_i = \\frac{n(n+1)}{2}
$$

## 圖表

```mermaid
flowchart LR
    A[寫作] --> B{滿意嗎？}
    B -->|是| C[儲存]
    B -->|否| A
```

## 程式碼

```rust
fn main() {
    println!(\"hello, openmd\");
}
```

[^1]: 註腳會彙總在文件末尾。
";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::all_langs;

    #[test]
    fn welcome_documents_cover_the_main_features() {
        for lang in all_langs() {
            let doc = welcome_document(lang);
            assert!(doc.starts_with("# "), "{lang:?} starts with a heading");
            for needle in [
                "## ",        // section headings
                "- [ ]",      // task list
                "| --- |",    // table
                "$E = mc^2$", // inline math
                "$$",         // display math
                "```mermaid", // diagram
                "```rust",    // code block
                "[!NOTE]",    // callout
                "[^1]",       // footnote
            ] {
                assert!(doc.contains(needle), "{lang:?} welcome misses {needle:?}");
            }
            // Concise tour, not a marketing page.
            assert!(doc.lines().count() < 70, "{lang:?} welcome too long");
        }
        // The three languages are distinct documents.
        assert_ne!(welcome_document(Lang::En), welcome_document(Lang::ZhCn));
        assert_ne!(welcome_document(Lang::ZhCn), welcome_document(Lang::ZhTw));
    }
}
