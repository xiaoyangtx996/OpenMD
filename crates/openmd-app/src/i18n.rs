//! Interface language: English, Simplified Chinese (zh-CN) and
//! Traditional Chinese (zh-TW, full coverage — every key in
//! `ALL_KEYS` has a zh-TW entry in `pair_tw`, enforced by test).
//!
//! Every user-facing string in the app goes through this table —
//! menus, sidebar, status bar, dialogs, the settings panel, Quick
//! Open, file search, the floating toolbar and status messages — so a
//! language switch touches no other code. Code, file paths and the
//! Markdown content itself are never translated. Adding a language
//! means adding one column to `pair()` and one `Lang` variant.
//!
//! Default language follows the system locale (`LANGUAGE`, then
//! `LC_ALL`, `LC_MESSAGES`, `LANG`): any `zh*` locale selects zh-CN,
//! anything else (or no locale at all) selects English.

/// Supported interface languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    ZhCn,
    ZhTw,
}

impl Lang {
    /// Config-file code for this language.
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::ZhCn => "zh-CN",
            Lang::ZhTw => "zh-TW",
        }
    }

    /// Display name shown in the language picker (in its own language).
    pub fn display_name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::ZhCn => "简体中文",
            Lang::ZhTw => "繁體中文",
        }
    }

    /// Parse a config-file code; unknown codes fall back to English.
    pub fn from_code(code: &str) -> Lang {
        match code.trim().to_ascii_lowercase().as_str() {
            "zh-tw" | "zh_tw" | "zh-hk" | "zh_hk" | "zh-mo" | "zh-hant"
            | "zh-hant-tw" | "zh-hant-hk" => Lang::ZhTw,
            "zh-cn" | "zh_cn" | "zh" | "zh-hans" | "zh-hans-cn" => Lang::ZhCn,
            _ => Lang::En,
        }
    }
}

/// All supported languages, in picker order.
pub fn all_langs() -> [Lang; 3] {
    [Lang::En, Lang::ZhCn, Lang::ZhTw]
}

/// Detect the default language from the system locale. Checks
/// `LANGUAGE` (may hold a `:`-separated list), then `LC_ALL`,
/// `LC_MESSAGES`, then `LANG`. `zh_TW` / `zh_HK` / `zh_MO` /
/// `zh_Hant` select zh-TW, other `zh*` selects zh-CN; anything
/// else — including no locale at all — selects English.
pub fn detect_system_lang() -> Lang {
    for var in ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            let first = val.split([':', ';']).next().unwrap_or("").trim();
            if first.is_empty() {
                continue;
            }
            let lower = first.to_ascii_lowercase();
            if lower.starts_with("zh") {
                if lower.contains("tw")
                    || lower.contains("hk")
                    || lower.contains("mo")
                    || lower.contains("hant")
                {
                    return Lang::ZhTw;
                }
                return Lang::ZhCn;
            }
            if lower.starts_with("en") || lower == "c" || lower == "posix" {
                return Lang::En;
            }
            // Some other locale (e.g. de_DE): not supported yet → English.
            return Lang::En;
        }
    }
    Lang::En
}

/// (English, Chinese) text for one key, or `None` for an unknown key.
fn pair(key: &str) -> Option<(&'static str, &'static str)> {
    let (en, zh) = match key {
        // -- menus -------------------------------------------------------
        "menu.file" => ("File", "文件"),
        "menu.edit" => ("Edit", "编辑"),
        "menu.paragraph" => ("Paragraph", "段落"),
        "menu.format" => ("Format", "格式"),
        "menu.view" => ("View", "视图"),
        "menu.themes" => ("Themes", "主题"),
        "menu.help" => ("Help", "帮助"),
        "menu.insert" => ("Insert", "插入"),
        "file.new" => ("New", "新建"),
        "file.new_window" => ("New Window", "新建窗口"),
        "file.open" => ("Open…", "打开…"),
        "file.open_folder" => ("Open Folder…", "打开文件夹…"),
        "file.save" => ("Save", "保存"),
        "file.save_as" => ("Save As…", "另存为…"),
        "file.export_html" => ("Export HTML", "导出 HTML"),
        "file.export_pdf" => ("Export PDF", "导出 PDF"),
        "file.export_pandoc" => ("Export with Pandoc", "用 Pandoc 导出"),
        "file.import_pandoc" => ("Import with Pandoc", "用 Pandoc 导入"),
        "file.settings" => ("Settings…", "设置…"),
        "file.close" => ("Close", "关闭"),
        "file.quick_open" => ("Quick Open", "快速打开"),
        "file.recent" => ("Recent Files", "最近文件"),
        "file.recent_none" => ("(No recent files)", "（暂无最近文件）"),
        "file.recent_clear" => ("Clear Recent Files", "清除最近文件"),
        "file.reopen_closed" => ("Reopen Closed File", "重新打开已关闭文件"),
        "edit.undo" => ("Undo", "撤销"),
        "edit.redo" => ("Redo", "重做"),
        "edit.cut" => ("Cut", "剪切"),
        "edit.copy" => ("Copy", "复制"),
        "edit.copy_html" => ("Copy as HTML", "复制为 HTML"),
        "edit.paste" => ("Paste", "粘贴"),
        "edit.copy_markdown" => ("Copy as Markdown", "复制为 Markdown"),
        "edit.find" => ("Find…", "查找…"),
        "edit.replace" => ("Replace…", "替换…"),
        "edit.select_all" => ("Select All", "全选"),
        "para.heading" => ("Heading {}", "标题 {}"),
        "para.paragraph" => ("Paragraph", "正文"),
        "para.table" => ("Table", "表格"),
        "para.code_block" => ("Code Block", "代码块"),
        "para.quote" => ("Quote", "引用"),
        "para.math_block" => ("Math Block", "数学公式块"),
        "para.ordered_list" => ("Ordered List", "有序列表"),
        "para.unordered_list" => ("Unordered List", "无序列表"),
        "para.task_list" => ("Task List", "任务列表"),
        "para.toc" => ("Table of Contents", "目录"),
        "para.yaml_front_matter" => ("YAML Front Matter", "YAML 前置信息"),
        "para.horizontal_rule" => ("Horizontal Rule", "分隔线"),
        "para.not_in_v4" => ("(not in v4)", "（v4 未实现）"),
        "fmt.bold" => ("Bold", "粗体"),
        "fmt.italic" => ("Italic", "斜体"),
        "fmt.inline_code" => ("Inline Code", "行内代码"),
        "fmt.strikethrough" => ("Strikethrough", "删除线"),
        "fmt.link" => ("Link", "超链接"),
        "fmt.image" => ("Image…", "图片…"),
        "fmt.underline" => ("Underline", "下划线"),
        "fmt.clear_format" => ("Clear Format", "清除格式"),
        "fmt.highlight" => ("Highlight", "高亮"),
        "fmt.superscript" => ("Superscript", "上标"),
        "fmt.subscript" => ("Subscript", "下标"),
        "view.sidebar" => ("Sidebar", "侧边栏"),
        "view.preview" => ("Preview (WYSIWYG)", "预览（所见即所得）"),
        "view.source" => ("Source Code Mode", "源码模式"),
        "view.split" => ("Split View", "分栏视图"),
        "view.zoom_in" => ("Zoom In", "放大"),
        "view.zoom_out" => ("Zoom Out", "缩小"),
        "view.actual_size" => ("Actual Size", "实际大小"),
        "view.code_line_numbers" => ("Code block line numbers", "代码块行号"),
        "view.focus_mode" => ("Focus Mode", "专注模式"),
        "view.typewriter_mode" => ("Typewriter Mode", "打字机模式"),
        "view.quick_open" => ("Quick Open", "快速打开"),
        "view.floating_toolbar" => ("Floating toolbar", "浮动工具栏"),
        "view.file_search" => ("Search in Files", "文件内搜索"),
        "help.about" => ("About OpenMD", "关于 OpenMD"),
        "help.check_updates" => ("Check for Updates…", "检查更新…"),
        "help.md_reference" => ("Markdown Reference", "Markdown 参考"),
        // -- sidebar ------------------------------------------------------
        "sidebar.files" => ("Files", "文件"),
        "sidebar.outline" => ("Outline", "大纲"),
        "sidebar.articles" => ("Articles", "文章"),
        "sidebar.file_tree" => ("File Tree", "文件树"),
        "sidebar.search" => ("Search", "搜索"),
        "sidebar.new_file" => ("＋ New file", "＋ 新建文件"),
        "sidebar.open_folder" => ("Open folder…", "打开文件夹…"),
        "sidebar.no_folder" => ("No folder open.", "未打开文件夹。"),
        "sidebar.no_folder_hint" => (
            "Use File → Open Folder to browse a folder here.",
            "使用“文件 → 打开文件夹”在此浏览文件夹。",
        ),
        "sidebar.no_headings" => ("No headings in this document.", "本文档没有标题。"),
        "sidebar.open_folder_first" => (
            "Open a folder first (File → Open Folder).",
            "请先打开一个文件夹（文件 → 打开文件夹）。",
        ),
        "sidebar.only_markdown" => (
            "Only Markdown/text files can be opened.",
            "只能打开 Markdown/文本文件。",
        ),
        "sidebar.search_in_files" => ("Search in files:", "文件内搜索："),
        "sidebar.search_hint" => (
            "Searches all Markdown files in the current folder (and subfolders), respecting .gitignore. Click a result to open it.",
            "搜索当前文件夹（含子文件夹）内全部 Markdown 文件，遵守 .gitignore。点击结果打开文件。",
        ),
        "sidebar.no_results" => ("No matches.", "没有匹配结果。"),
        "sidebar.matches" => ("{} matches", "{} 个匹配"),
        "sidebar.search_button" => ("Search", "搜索"),
        "sidebar.show_hidden" => ("Show hidden files", "显示隐藏文件"),
        "sidebar.filter" => ("Filter:", "过滤："),
        "sidebar.rename" => ("Rename…", "重命名…"),
        "sidebar.delete" => ("Delete", "删除文件"),
        // -- status bar ---------------------------------------------------
        "status.sidebar" => ("☰ Sidebar", "☰ 侧边栏"),
        "status.source" => ("</> Source", "</> 源码"),
        "status.saved" => ("Saved", "已保存"),
        "status.file_deleted" => ("⚠ File deleted on disk", "⚠ 文件已被外部删除"),
        "status.unsaved" => ("● Unsaved", "● 未保存"),
        "status.words" => ("{} words", "{} 词"),
        "status.chars" => ("{} chars", "{} 字符"),
        "status.lines" => ("{} lines", "{} 行"),
        "status.read" => ("{} min read", "阅读约 {} 分钟"),
        "status.detail_title" => ("Word Count", "字数统计"),
        "status.detail_words" => ("Words: {}", "词数：{}"),
        "status.detail_chars" => ("Characters: {}", "字符数：{}"),
        "status.detail_chars_no_spaces" => ("Characters (no spaces): {}", "字符数（不含空格）：{}"),
        "status.detail_lines" => ("Lines: {}", "行数：{}"),
        "status.detail_paragraphs" => ("Paragraphs: {}", "段落数：{}"),
        "status.detail_headings" => ("Headings: {}", "标题数：{}"),
        "status.detail_reading" => ("Reading time: {} min", "阅读时间：约 {} 分钟"),
        "status.focus" => ("Focus", "专注"),
        "status.typewriter" => ("Typewriter", "打字机"),
        "status.spell_off" => ("Spell: off", "拼写：关闭"),
        "status.spell_no_dict" => ("Spell: no dictionary", "拼写：无词典"),
        "status.spell_ok" => ("Spell: {} ✓", "拼写：{} ✓"),
        "status.spell_loading" => ("Spell: {} …", "拼写：{} …"),
        "status.spell_errors" => ("Spell: {}: {} errors", "拼写：{}：{} 个错误"),
        "status.spell_missing_lang" => ("Spell: {} (no dictionary)", "拼写：{}（无词典）"),
        // -- find / replace bar -------------------------------------------
        "search.find" => ("Find:", "查找："),
        "search.replace" => ("Replace:", "替换："),
        "search.replace_btn" => ("Replace", "替换"),
        "search.replace_all" => ("Replace All", "全部替换"),
        "search.case_sensitive" => ("Aa Match case", "Aa 区分大小写"),
        "search.whole_word" => ("Whole word", "整词匹配"),
        "search.no_results" => ("No results", "无结果"),
        "search.hint" => ("Find in document", "在文档中查找"),
        "search.previous" => ("Previous match (Shift+Enter)", "上一个匹配（Shift+Enter）"),
        "search.next_match" => ("Next match (Enter)", "下一个匹配（Enter）"),
        "search.close" => ("Close find (Esc)", "关闭查找（Esc）"),
        "status.sidebar_tip" => ("Toggle sidebar", "切换侧边栏"),
        "status.source_tip" => ("Toggle source mode (Ctrl+/)", "切换源码模式（Ctrl+/）"),
        "status.words_tip" => ("Word count details", "字数统计详情"),
        "status.spell_tip" => ("Toggle spellcheck", "切换拼写检查"),
        "sidebar.no_headings_match" => ("No headings match the filter.", "没有与过滤条件匹配的标题。"),
        "sidebar.no_files_match" => ("No files match the filter.", "没有与过滤条件匹配的文件。"),
        "render.start_typing" => ("Start typing…", "开始输入…"),
        "msg.delete_failed" => ("Delete failed: {}", "删除失败：{}"),
        "msg.drop_hint" => ("Drop to open / insert", "松开以打开 / 插入"),
        // -- dialogs -------------------------------------------------------
        "dlg.draft_title" => ("Unsaved draft found", "发现未保存的草稿"),
        "dlg.draft_body" => (
            "A newer unsaved draft exists for this document. Restore it?",
            "本文档存在更新的未保存草稿，是否恢复？",
        ),
        "dlg.restore" => ("Restore draft", "恢复草稿"),
        "dlg.discard" => ("Discard draft", "丢弃草稿"),
        "dlg.discard_all" => ("Discard all drafts", "全部丢弃"),
        "dlg.discard_all_confirm" => (
            "Discard this draft and all {} remaining draft(s)? This cannot be undone.",
            "丢弃这份及其余 {} 份草稿？此操作不可撤销。",
        ),
        "dlg.later" => ("Later", "稍后"),
        "dlg.untitled_draft_body" => (
            "An unsaved untitled draft was found. Restore it? If a document is already open, the draft opens in a new window and your current document stays untouched.",
            "发现一份未保存的未命名草稿，是否恢复？若已有文档打开，草稿将在新窗口中打开，当前文档不受影响。",
        ),
        "dlg.draft_more" => ("({} more draft(s) to review after this one.)", "（之后还有 {} 份草稿待处理。）"),
        "dlg.about_title" => ("About OpenMD", "关于 OpenMD"),
        "dlg.about_body1" => (
            "A Typora-style WYSIWYG Markdown editor, written in Rust with egui.",
            "一款 Typora 风格的所见即所得 Markdown 编辑器，用 Rust 与 egui 编写。",
        ),
        "dlg.about_body2" => (
            "MIT licensed. Built from scratch — no Typora code or assets.",
            "MIT 开源协议。从零编写，不含 Typora 代码或资源。",
        ),
        "dlg.about_body3" => (
            "Features: live editing, source/split views, file tree, outline, themes, HTML/PDF export.",
            "功能：实时编辑、源码/分栏视图、文件树、大纲、主题、HTML/PDF 导出。",
        ),
        "dlg.pandoc_missing_title" => ("Pandoc is not installed", "未安装 Pandoc"),
        "dlg.pandoc_missing_body" => (
            "Pandoc ≥ 2.0 is required for Word / OpenOffice / EPUB / LaTeX / MediaWiki export and for importing other formats.\n\nInstall it, then try again:\n• Ubuntu / Debian:  sudo apt install pandoc\n• macOS:            brew install pandoc\n• Windows:          choco install pandoc\n• Or download it from https://pandoc.org/installing.html",
            "导出 Word / OpenOffice / EPUB / LaTeX / MediaWiki 与导入其他格式需要 Pandoc ≥ 2.0。\n\n请先安装，再重试：\n• Ubuntu / Debian：sudo apt install pandoc\n• macOS：brew install pandoc\n• Windows：choco install pandoc\n• 或从 https://pandoc.org/installing.html 下载",
        ),
        "dlg.rename_title" => ("Rename file", "重命名文件"),
        "dlg.rename_btn" => ("Rename", "重命名"),
        "dlg.new_file_title" => ("New file", "新建文件"),
        "dlg.new_file_label" => ("File name (in the current folder):", "文件名（位于当前文件夹）："),
        "dlg.create" => ("Create", "创建"),
        "dlg.delete_title" => ("Delete file", "删除文件"),
        "dlg.delete_body" => ("Delete {}?", "删除 {}？"),
        "dlg.delete_btn" => ("Delete", "删除"),
        "dlg.cancel" => ("Cancel", "取消"),
        "dlg.save" => ("Save", "保存"),
        "dlg.exit_title" => ("Unsaved changes", "有未保存的修改"),
        "dlg.exit_body" => ("Save changes before closing?", "关闭前保存修改吗？"),
        "dlg.new_body" => ("Save changes before creating a new document?", "新建文档前保存修改吗？"),
        "dlg.close_body" => ("Save changes before closing this document?", "关闭此文档前保存修改吗？"),
        "dlg.open_body" => ("Save changes before opening {}?", "打开 {} 前保存修改吗？"),
        "dlg.exit_discard" => ("Don't save", "不保存"),
        "dlg.close" => ("Close", "关闭"),
        "dlg.external_title" => ("File changed on disk", "文件已被外部修改"),
        "dlg.external_body" => (
            "{} was modified outside OpenMD. Reload it from disk, or keep your version?",
            "{} 已在 OpenMD 之外被修改。重新从磁盘载入，还是保留你的版本？",
        ),
        "dlg.external_save_body" => (
            "{} was modified outside OpenMD since you opened it. Overwriting will discard the external changes.",
            "{} 自打开后已在 OpenMD 之外被修改，覆盖保存将丢弃外部修改。",
        ),
        "dlg.external_reload" => ("Reload from disk", "从磁盘重新载入"),
        "dlg.external_keep" => ("Keep my version", "保留我的版本"),
        "dlg.external_overwrite" => ("Overwrite", "覆盖保存"),
        "dlg.link_title" => ("Open local file?", "打开本地文件？"),
        "dlg.link_body" => (
            "This link points to a local file outside the document folder, or to a file type that can carry active content:\n\n{}\n\nOpen it?",
            "此链接指向文档文件夹之外的本地文件，或可能包含活动内容的文件类型：\n\n{}\n\n要打开吗？",
        ),
        "dlg.link_open" => ("Open", "打开"),
        "dlg.encoding_title" => ("Encoding problem", "编码问题"),
        "dlg.encoding_save_body" => (
            "{} has an encoding problem ({}): OpenMD may have decoded it incorrectly and the text may be garbled. Overwriting will replace the original bytes with the text as shown, encoded as UTF-8 — the original cannot be recovered. Use Save As to keep the original file untouched.",
            "{} 存在编码问题（{}）：OpenMD 可能已误解码，文本可能为乱码。覆盖保存将以 UTF-8 写入当前显示的文本并替换原始字节，原文将无法恢复。另存为可保留原文件不动。",
        ),
        "dlg.encoding_overwrite_utf8" => ("Overwrite as UTF-8", "仍以 UTF-8 覆盖"),
        "dlg.encoding_keep_original" => ("Save in original encoding ({})", "按原编码保存（{}）"),
        "msg.encoding_suspect" => (
            "⚠ Encoding problem ({}) — text may be garbled. In-place save is blocked to protect the original; use Save As or confirm the overwrite.",
            "⚠ 编码问题（{}），可能显示乱码。为保护原文已阻止原地保存；请另存为，或确认覆盖。",
        ),
        // -- settings -----------------------------------------------------
        "settings.title" => ("Settings", "设置"),
        "settings.general" => ("General", "通用"),
        "settings.editor" => ("Editor", "编辑器"),
        "settings.markdown" => ("Markdown", "Markdown"),
        "settings.export" => ("Export", "导出"),
        "settings.image" => ("Image", "图片"),
        "settings.appearance" => ("Appearance", "外观"),
        "settings.advanced" => ("Advanced", "高级"),
        "settings.language" => ("Language", "语言"),
        "settings.sec_startup" => ("Startup", "启动"),
        "settings.sec_save" => ("Save & Recover", "保存与恢复"),
        "settings.sec_window" => ("Window", "窗口"),
        "settings.sec_typography" => ("Typography", "排版"),
        "settings.sec_spell" => ("Spell Checking", "拼写检查"),
        "settings.sec_editing" => ("Editing", "编辑"),
        "settings.sec_extensions" => ("Extensions", "扩展"),
        "settings.sec_pdf" => ("PDF", "PDF"),
        "settings.sec_html" => ("HTML", "HTML"),
        "settings.sec_insert_image" => ("When Inserting Images", "插入图片时"),
        "settings.sec_upload" => ("Upload", "上传"),
        "settings.sec_interface" => ("Interface", "界面"),
        "settings.sec_keybindings" => ("Keybindings", "快捷键"),
        "settings.sec_files" => ("Themes & Files", "主题与文件"),
        "settings.sec_paths" => ("Paths", "路径"),
        "settings.language_note" => (
            "Applies immediately; saved to config.json.",
            "立即生效，并保存到 config.json。",
        ),
        "settings.restore_session" => ("Restore last document at startup", "启动时恢复上次打开的文档"),
        "settings.autosave" => ("Autosave (minutes, 0 = off)", "自动保存（分钟，0 表示关闭）"),
        "settings.auto_hide_menu" => ("Auto-hide menu bar", "自动隐藏菜单栏"),
        "settings.confirm_exit" => (
            "Confirm before quitting with unsaved changes",
            "退出时有未保存更改则确认",
        ),
        "settings.default_font" => ("Default font family", "默认字体"),
        "settings.font_size" => ("Font size", "字号"),
        "settings.line_height" => ("Line height", "行高"),
        "settings.tab_width" => ("Tab width", "制表符宽度"),
        "settings.auto_pair" => ("Auto-pair brackets and quotes", "自动补全括号和引号"),
        "settings.smart_punct" => ("Smart punctuation", "智能标点"),
        "settings.spellcheck" => ("Spell checking", "拼写检查"),
        "settings.spell_dict" => ("Dictionary: {}", "词典：{}"),
        "settings.spell_download" => ("Download dictionary", "下载词典"),
        "settings.spell_language" => ("Spellcheck language", "拼写检查语言"),
        "settings.spell_dict_missing" => (
            "No usable dictionary for {} — spellcheck is paused. Install a Hunspell dictionary (.aff + .dic) in the system hunspell folder or the OpenMD config folder's dictionaries subfolder, or choose another language.",
            "未找到可用的 {} 词典——拼写检查已暂停。请将 Hunspell 词典（.aff + .dic）安装到系统 hunspell 目录或 OpenMD 配置目录的 dictionaries 子目录，或选择其他语言。",
        ),
        "spell.ignore" => ("Ignore", "忽略"),
        "spell.add_to_dictionary" => ("Add to dictionary", "加入词典"),
        "spell.no_suggestions" => ("No suggestions", "无建议"),
        "settings.first_indent" => ("First-line indent", "首行缩进"),
        "settings.code_line_numbers" => (
            "Show line numbers in code blocks",
            "代码块显示行号",
        ),
        "settings.extensions_title" => (
            "Markdown extensions (all on by default for new installs):",
            "Markdown 扩展（新安装默认全部开启）：",
        ),
        "settings.inline_math" => ("Inline math $...$", "行内数学 $...$"),
        "settings.subscript" => ("Subscript ~...~", "下标 ~...~"),
        "settings.superscript" => ("Superscript ^...^", "上标 ^...^"),
        "settings.highlight" => ("Highlight ==...==", "高亮 ==...=="),
        "settings.diagrams" => (
            "Diagrams (Mermaid / flow / sequence)",
            "图表（Mermaid / flow / sequence）",
        ),
        "settings.callouts" => ("Callouts (> [!NOTE])", "提示块（> [!NOTE]）"),
        "settings.export_folder" => (
            "Export folder (empty = document folder)",
            "导出文件夹（留空为文档所在文件夹）",
        ),
        "settings.pdf_styles" => ("Include theme styles in PDF export", "PDF 导出包含主题样式"),
        "settings.img_relative" => ("Use relative path if possible", "尽可能使用相对路径"),
        "settings.img_copy_folder" => ("Copy images to folder:", "复制图片到文件夹："),
        "settings.img_copy_hint" => (
            "Empty = keep images where they are. Set to copy inserted images into that folder (relative to the document) and record it in YAML as typora-copy-images-to.",
            "留空表示图片保留原处。设置后，插入的图片会复制到该文件夹（相对于文档），并在 YAML 中记录为 typora-copy-images-to。",
        ),
        "settings.img_picgo" => ("Upload images via PicGo on insert", "插入时通过 PicGo 上传图片"),
        "settings.img_picgo_hint" => (
            "PicGo must be running (http://127.0.0.1:36677); otherwise the local path is kept.",
            "PicGo 必须正在运行（http://127.0.0.1:36677），否则保留本地路径。",
        ),
        "settings.theme" => ("Theme", "主题"),
        "settings.floating_toolbar" => (
            "Show floating toolbar when text is selected",
            "选中文字时显示浮动工具栏",
        ),
        "settings.advanced_open_keys" => (
            "Open keybindings file (conf.user.json)",
            "打开快捷键文件（conf.user.json）",
        ),
        "settings.advanced_reload_keys" => ("Reload keybindings", "重新加载快捷键"),
        "settings.advanced_open_themes" => ("Open user themes folder", "打开用户主题文件夹"),
        "settings.advanced_open_config" => ("Open config file (config.json)", "打开配置文件（config.json）"),
        "settings.advanced_keys_hint" => (
            "Edit conf.user.json to remap shortcuts by command name; changes apply on reload or restart.",
            "编辑 conf.user.json 可按命令名重映射快捷键；重新加载或重启后生效。",
        ),
        "settings.advanced_themes_hint" => (
            "Put .css token themes in the themes folder; they appear in the Themes menu. base.user.css overrides all themes; <Theme>.user.css overrides one theme.",
            "把 .css token 主题放进主题文件夹，它们会出现在主题菜单中。base.user.css 覆盖全部主题；<主题名>.user.css 只覆盖该主题。",
        ),
        "settings.config_path" => ("Config file:", "配置文件："),
        "settings.keybindings_path" => ("Keybindings file:", "快捷键文件："),
        "settings.themes_path" => ("Themes folder:", "主题文件夹："),
        "file.print" => ("Print…", "打印…"),
        "file.export_html_plain" => ("Export HTML (without styles)", "导出 HTML（无样式）"),
        "file.export_png" => ("Export PNG", "导出 PNG"),
        "file.export_previous" => ("Export with Previous", "按上次设置导出"),
        "fmt.image_url" => ("Image from Clipboard URL", "从剪贴板 URL 插入图片"),
        "fmt.upload_all_images" => ("Upload All Local Images", "上传全部本地图片"),
        "settings.html_images" => ("HTML export local images", "HTML 导出本地图片"),
        "settings.html_images_embed" => ("Embed (data URI)", "内嵌（data URI）"),
        "settings.html_images_copy" => ("Copy to assets folder", "复制到 assets 文件夹"),
        "settings.html_images_keep" => ("Keep path (rewritten)", "保留路径（重写相对路径）"),
        "settings.html_sanitize" => ("Sanitise raw HTML in export (off = verbatim passthrough)", "导出时净化 Raw HTML（关 = 原样透传）"),
        "settings.pdf_page_size" => ("PDF page size", "PDF 纸张"),
        "settings.pdf_margin" => ("PDF margin (mm)", "PDF 边距（mm）"),
        "settings.pdf_page_numbers" => ("PDF page numbers", "PDF 页码"),
        "settings.pdf_header" => ("PDF header ({title} {page} {pages})", "PDF 页眉（{title} {page} {pages}）"),
        "settings.pdf_footer" => ("PDF footer ({title} {page} {pages})", "PDF 页脚（{title} {page} {pages}）"),
        "settings.img_uploader" => ("Image uploader", "图片上传器"),
        "settings.img_uploader_picgo" => ("PicGo", "PicGo 上传器"),
        "settings.img_uploader_custom" => ("Custom command", "自定义命令"),
        "settings.img_uploader_command" => ("Uploader command ({path} = image path; stdout URL)", "上传命令（{path} = 图片路径；输出 URL）"),
        "msg.exported_png" => ("Exported PNG to {}", "已导出 PNG 到 {}"),
        "msg.export_png_failed" => ("PNG export failed: {}", "PNG 导出失败：{}"),
        "msg.print_failed" => ("Print failed", "打印失败"),
        "msg.print_failed_detail" => ("Print failed: {}", "打印失败：{}"),
        "msg.no_previous_export" => ("No previous export yet", "尚无上次导出记录"),
        "msg.image_url_inserted" => ("Image URL inserted", "已插入图片 URL"),
        "msg.no_image_url_in_clipboard" => ("Clipboard does not contain an image URL", "剪贴板中没有图片 URL"),
        "msg.image_url_checking" => ("Checking image URL…", "正在检查图片 URL…"),
        "msg.image_url_rejected" => ("Image URL not inserted: {}", "未插入图片 URL：{}"),
        "msg.no_local_images" => ("No local images to upload", "没有可上传的本地图片"),
        "msg.images_uploaded" => ("Uploaded {} image(s)", "已上传 {} 张图片"),
        "msg.images_upload_partial" => ("Uploaded {} image(s); failed: {}", "已上传 {} 张图片；失败：{}"),
        "msg.unsupported_dropped_file" => ("Unsupported dropped file: .{}", "不支持拖入的文件：.{}"),
        // -- quick open ---------------------------------------------------
        "qo.title" => ("Quick Open", "快速打开"),
        "qo.hint" => (
            "Type to filter files in the current folder (and subfolders). Enter opens the first match.",
            "输入以筛选当前文件夹（含子文件夹）中的文件，回车打开第一个匹配。",
        ),
        "qo.no_results" => ("No matching files.", "没有匹配的文件。"),
        "qo.empty_folder" => ("No folder open — open a folder first.", "未打开文件夹，请先打开一个文件夹。"),
        "qo.files_indexed" => ("{} files indexed", "已索引 {} 个文件"),
        // -- rendered document ---------------------------------------------
        "render.empty_doc" => (
            "Empty document — type in Source mode (Ctrl+/) or click “New paragraph” below.",
            "空文档——在源码模式（Ctrl+/）中输入，或点击下方的“新建段落”按钮。",
        ),
        "render.new_paragraph" => ("＋ New paragraph", "＋ 新建段落"),
        "render.footnotes" => ("Footnotes", "脚注"),
        "render.contents" => ("Contents", "目录"),
        "render.table" => ("Table", "表格"),
        "render.add_row" => ("+ Row", "+ 行"),
        "render.del_row" => ("− Row", "− 行"),
        "render.add_col" => ("+ Col", "+ 列"),
        "render.del_col" => ("− Col", "− 列"),
        "table.drag_col" => ("Drag to reorder column", "拖动以重排列"),
        "table.drag_row" => ("Drag to reorder row", "拖动以重排行"),
        "table.drag_col_width" => ("Drag to resize column", "拖动以调整列宽"),
        "table.menu_insert_row_above" => ("Insert row above", "在上方插入行"),
        "table.menu_insert_row_below" => ("Insert row below", "在下方插入行"),
        "table.menu_delete_row" => ("Delete row", "删除行"),
        "table.menu_move_row_up" => ("Move row up", "上移行"),
        "table.menu_move_row_down" => ("Move row down", "下移行"),
        "table.menu_insert_col_left" => ("Insert column left", "在左侧插入列"),
        "table.menu_insert_col_right" => ("Insert column right", "在右侧插入列"),
        "table.menu_delete_col" => ("Delete column", "删除列"),
        "table.menu_move_col_left" => ("Move column left", "左移列"),
        "table.menu_move_col_right" => ("Move column right", "右移列"),
        "table.menu_align_left" => ("Align column left", "列左对齐"),
        "table.menu_align_center" => ("Align column center", "列居中对齐"),
        "table.menu_align_right" => ("Align column right", "列右对齐"),
        "render.copy" => ("Copy", "复制"),
        "render.code_fold" => ("Fold code block", "折叠代码块"),
        "render.code_unfold" => ("Unfold code block", "展开代码块"),
        "render.code_folded" => ("… {} lines hidden", "… 已隐藏 {} 行"),
        "render.width" => ("Width:", "宽度："),
        "render.edit_source" => ("Edit source", "编辑源码"),
        "render.img_unavailable" => ("[image unavailable: {}]", "[图片不可用：{}]"),
        "render.img_loading" => ("[loading image: {}…]", "[正在加载图片：{}…]"),
        "render.img_retrying" => ("[image failed to load, retrying: {}…]", "[图片加载失败，正在重试：{}…]"),
        "render.img_retry" => ("Retry", "重试"),
        // -- status messages ------------------------------------------------
        "msg.ready" => ("Ready", "就绪"),
        "msg.config_corrupt" => (
            "Config file was corrupt; using defaults, original backed up to {}",
            "配置文件损坏，已使用默认设置，原文件备份到 {}",
        ),
        "msg.config_corrupt_no_backup" => (
            "Config file was corrupt and could not be backed up: {}",
            "配置文件损坏且无法备份：{}",
        ),
        "table.insert_title" => ("Insert Table", "插入表格"),
        "table.size" => ("{} rows × {} columns", "{} 行 × {} 列"),
        "table.rows_incl_header" => ("Rows include the header row", "行数含表头"),
        "table.custom" => ("Custom:", "自定义："),
        "table.rows" => ("Rows", "行"),
        "table.columns" => ("Columns", "列"),
        "table.insert_btn" => ("Insert", "插入"),
        "msg.opened" => ("Opened {}", "已打开 {}"),
        "err.permission_denied" => ("permission denied", "权限不足"),
        "err.not_found" => ("file not found", "文件不存在"),
        "err.already_exists" => ("already exists", "已存在"),
        "err.is_directory" => ("is a directory", "是目录"),
        "err.not_directory" => ("not a directory", "不是目录"),
        "err.connection_refused" => ("connection refused", "连接被拒绝"),
        "err.timed_out" => ("timed out", "超时"),
        "err.network_unreachable" => ("network unreachable", "网络不可达"),
        "err.dns_failed" => ("DNS lookup failed", "DNS 解析失败"),
        "err.no_space" => ("no space left on device", "磁盘空间不足"),
        "err.read_only_fs" => ("read-only file system", "只读文件系统"),
        "err.broken_pipe" => ("broken pipe", "管道已断开"),
        "msg.binary_file" => ("{} looks like a binary file, not text — not opened", "{} 看起来是二进制文件而非文本，未打开"),
        "msg.file_renamed" => ("File was renamed on disk; now editing {}", "文件已被外部重命名，现编辑 {}"),
        "msg.open_failed" => ("Could not open {}: {}", "无法打开 {}：{}"),
        "msg.file_too_large" => ("Could not open {}: {} exceeds the {} limit", "无法打开 {}：{} 超过 {} 上限"),
        "msg.loading_file" => ("Opening {} ({})…", "正在打开 {}（{}）…"),
        "msg.loading_reading" => ("Reading", "读取中"),
        "msg.loading_decoding" => ("Decoding", "解码中"),
        "msg.loading_parsing" => ("Parsing", "解析中"),
        "msg.loading_cancelled" => ("Open cancelled", "已取消打开"),
        "msg.loader_stopped" => ("the background loader stopped unexpectedly", "后台加载意外停止"),
        "status.large_file" => ("Large file · {}", "大文件 · {}"),
        "msg.saved" => ("Saved {}", "已保存 {}"),
        "msg.save_failed" => ("Save failed: {}", "保存失败：{}"),
        "msg.save_cancelled" => ("Save cancelled", "已取消保存"),
        "msg.dialog_unavailable" => ("File dialog unavailable (no desktop portal?); nothing was opened or saved", "文件对话框不可用（缺少桌面门户？），未打开或保存任何内容"),
        "dlg.save_as_encoding_title" => ("Save As Encoding", "另存为编码"),
        "dlg.save_as_encoding_body" => ("This document is in {} encoding. Choose the encoding for the new file:", "本文档为 {} 编码。请选择新文件的编码："),
        "dlg.encoding_keep" => ("Keep {}", "保留 {}"),
        "msg.new_document" => ("New document", "新建文档"),
        "msg.document_closed" => ("Document closed", "文档已关闭"),
        "msg.copied" => ("Copied to clipboard", "已复制到剪贴板"),
        "msg.copy_failed" => ("Copy failed: {}", "复制失败：{}"),
        "msg.clipboard_unavailable" => ("Clipboard unavailable: {}", "剪贴板不可用：{}"),
        "msg.settings_saved" => ("Settings saved", "设置已保存"),
        "msg.config_save_failed" => ("Could not save settings: {}", "无法保存设置：{}"),
        "msg.renamed" => ("Renamed", "已重命名"),
        "msg.rename_failed" => ("Rename failed: {}", "重命名失败：{}"),
        "msg.deleted" => ("Deleted", "已删除"),
        "msg.create_failed" => ("Create failed: {}", "创建失败：{}"),
        "msg.exported_html" => ("Exported HTML to {}", "已导出 HTML 到 {}"),
        "msg.export_html_failed" => ("HTML export failed: {}", "HTML 导出失败：{}"),
        "msg.exported_pdf" => ("Exported PDF to {}", "已导出 PDF 到 {}"),
        "msg.export_pdf_failed" => ("PDF export failed: {}", "PDF 导出失败：{}"),
        "msg.export_pdf_cancelled" => ("PDF export cancelled", "已取消 PDF 导出"),
        "msg.export_target_is_source" => (
            "Export target is the source document itself — choose another file",
            "导出目标就是源文档本身——请选择其他文件",
        ),
        "msg.export_target_busy" => (
            "Another export is already writing {}",
            "另一个导出正在写入 {}",
        ),
        "msg.exported_pdf_no_cjk" => (
            "Exported PDF to {} (no CJK font found: Chinese may not render)",
            "已导出 PDF 到 {}（未找到 CJK 字体：中文可能无法渲染）",
        ),
        "msg.pandoc_missing" => (
            "Pandoc is not installed — see the install instructions",
            "未安装 Pandoc——请查看安装说明",
        ),
        "msg.pandoc_exported" => ("Exported {} to {}", "已导出 {} 到 {}"),
        "msg.pandoc_export_failed" => ("Pandoc export failed: {}", "Pandoc 导出失败：{}"),
        "msg.pandoc_imported" => ("Imported {} to {}", "已导入 {} 到 {}"),
        "msg.pandoc_import_failed" => ("Pandoc import failed: {}", "Pandoc 导入失败：{}"),
        "msg.spell_enabled" => ("Spellcheck enabled", "拼写检查已开启"),
        "msg.spell_disabled" => ("Spellcheck disabled", "拼写检查已关闭"),
        "msg.smart_pasted" => ("Pasted as Markdown", "已粘贴为 Markdown"),
        "msg.spell_downloading" => ("Downloading dictionary…", "正在下载词典…"),
        "msg.spell_downloaded" => ("Dictionary downloaded", "词典已下载"),
        "msg.spell_download_failed" => ("Dictionary download failed: {}", "词典下载失败：{}"),
        "msg.spell_language_changed" => ("Spellcheck language: {}", "拼写检查语言：{}"),
        "msg.table_no_row" => (
            "Cursor is on the header — no row to delete",
            "光标在表头上——没有可删除的行",
        ),
        "msg.click_edit_first" => (
            "Click a block to edit it first, then format.",
            "请先点击一个段落进行编辑，再使用格式。",
        ),
        "msg.click_edit_heading" => (
            "Click a block to edit it first, then pick a heading level.",
            "请先点击一个段落进行编辑，再选择标题级别。",
        ),
        "msg.click_edit_quote" => (
            "Click a block to edit it first, then quote it.",
            "请先点击一个段落进行编辑，再引用。",
        ),
        "msg.click_edit_table" => (
            "Click a block to edit it first, then insert a table.",
            "请先点击一个段落进行编辑，再插入表格。",
        ),
        "msg.click_edit_code" => (
            "Click a block to edit it first, then insert a code block.",
            "请先点击一个段落进行编辑，再插入代码块。",
        ),
        "msg.click_edit_math" => (
            "Click a block to edit it first, then insert a math block.",
            "请先点击一个段落进行编辑，再插入数学公式块。",
        ),
        "msg.replaced" => ("Replaced {} occurrence(s)", "已替换 {} 处"),
        "msg.draft_restored" => ("Draft restored", "草稿已恢复"),
        "msg.picgo_uploaded" => ("Uploaded image via PicGo", "已通过 PicGo 上传图片"),
        "msg.picgo_uploaded_unreferenced" => ("Image uploaded, but its reference was edited meanwhile; local path kept. URL: {}", "图片已上传，但引用已被改动，保留本地路径。URL：{}"),
        "msg.image_copy_failed" => (
            "Could not copy image to folder (kept original path): {}",
            "无法复制图片到文件夹（保留原路径）：{}",
        ),
        "msg.picgo_failed" => (
            "PicGo upload failed (kept local path): {}",
            "PicGo 上传失败（保留本地路径）：{}",
        ),
        "msg.focus_on" => ("Focus mode on", "专注模式已开启"),
        "msg.focus_off" => ("Focus mode off", "专注模式已关闭"),
        "msg.typewriter_on" => ("Typewriter mode on", "打字机模式已开启"),
        "msg.typewriter_off" => ("Typewriter mode off", "打字机模式已关闭"),
        "msg.keys_reloaded" => ("Keybindings reloaded", "快捷键已重新加载"),
        "msg.keys_created" => ("Keybindings file created: {}", "快捷键文件已创建：{}"),
        "msg.open_failed_path" => ("Could not open {}: {}", "无法打开 {}：{}"),
        "msg.external_reloaded" => ("Reloaded {} (changed on disk)", "已重新载入 {}（磁盘上已变更）"),
        "msg.external_changed" => ("{} changed on disk", "{} 在磁盘上已变更"),
        "msg.no_closed_file" => ("No closed file to reopen", "没有可重新打开的已关闭文件"),
        "msg.link_blocked" => ("Blocked unsafe link: {}", "已阻止不安全的链接：{}"),
        "msg.link_target_missing" => ("link target does not exist", "链接目标不存在"),
        _ => return None,
    };
    Some((en, zh))
}

/// Every translation key in `pair()`. Adding a key there means
/// adding it here too (and to `pair_tw`); the coverage test fails
/// otherwise. Kept as data because a `match` cannot be enumerated.
#[cfg(test)]
pub const ALL_KEYS: &[&str] = &[
    "menu.file", "menu.edit", "menu.paragraph", "menu.format",
    "menu.view", "menu.themes", "menu.help", "menu.insert", "file.new",
    "file.new_window", "file.open", "file.open_folder", "file.save",
    "file.save_as", "file.export_html", "file.export_pdf", "file.export_pandoc",
    "file.import_pandoc", "file.settings", "file.close", "file.quick_open", "file.recent",
    "file.recent_none", "file.recent_clear", "file.reopen_closed",
    "edit.undo", "edit.redo", "edit.cut", "edit.copy", "edit.copy_html",
    "edit.paste", "edit.copy_markdown", "edit.find", "edit.replace",
    "edit.select_all", "para.heading", "para.paragraph", "para.table",
    "para.code_block", "para.quote", "para.math_block", "para.ordered_list",
    "para.unordered_list", "para.not_in_v4", "fmt.bold", "fmt.italic",
    "fmt.inline_code", "fmt.strikethrough", "fmt.link", "fmt.image",
    "fmt.underline", "fmt.clear_format", "view.sidebar", "view.preview",
    "view.source", "view.split", "view.zoom_in", "view.zoom_out",
    "view.actual_size", "view.code_line_numbers", "view.focus_mode", "view.typewriter_mode",
    "view.quick_open", "view.floating_toolbar", "view.file_search", "help.about",
    "help.check_updates", "help.md_reference", "sidebar.files", "sidebar.outline",
    "sidebar.articles", "sidebar.file_tree",
    "sidebar.search", "sidebar.new_file", "sidebar.open_folder", "sidebar.no_folder",
    "sidebar.no_folder_hint", "sidebar.no_headings", "sidebar.open_folder_first", "sidebar.only_markdown",
    "sidebar.search_in_files", "sidebar.search_hint", "sidebar.no_results", "sidebar.matches",
    "sidebar.search_button", "sidebar.show_hidden", "sidebar.filter",
    "sidebar.rename", "sidebar.delete", "status.sidebar", "status.source", "status.saved", "status.file_deleted",
    "status.unsaved", "status.words", "status.chars", "status.lines",
    "status.read", "status.focus", "status.typewriter", "status.spell_off",
    "status.detail_title", "status.detail_words", "status.detail_chars",
    "status.detail_chars_no_spaces", "status.detail_lines",
    "status.detail_paragraphs", "status.detail_headings", "status.detail_reading",
    "status.spell_no_dict", "status.spell_ok", "status.spell_loading", "status.spell_errors", "status.spell_missing_lang",
    "search.find", "search.replace", "search.replace_btn", "search.replace_all",
    "search.case_sensitive", "dlg.draft_title", "dlg.draft_body", "dlg.restore",
    "dlg.discard", "dlg.discard_all", "dlg.discard_all_confirm", "dlg.later", "dlg.untitled_draft_body", "dlg.draft_more", "dlg.about_title",
    "dlg.about_body1", "dlg.about_body2", "dlg.about_body3", "dlg.pandoc_missing_title",
    "dlg.pandoc_missing_body", "dlg.rename_title", "dlg.rename_btn", "dlg.new_file_title",
    "dlg.new_file_label", "dlg.create", "dlg.delete_title", "dlg.delete_body",
    "dlg.delete_btn", "dlg.cancel", "dlg.save", "dlg.exit_title",
    "dlg.exit_body", "dlg.new_body", "dlg.close_body", "dlg.open_body",
    "dlg.exit_discard", "dlg.close", "dlg.external_title", "dlg.external_body",
    "dlg.external_save_body", "dlg.external_reload", "dlg.external_keep",
    "dlg.external_overwrite", "dlg.link_title", "dlg.link_body", "dlg.link_open",
    "dlg.encoding_title", "dlg.encoding_save_body", "dlg.encoding_overwrite_utf8", "dlg.encoding_keep_original",
    "msg.encoding_suspect",
    "settings.title", "settings.sec_startup", "settings.sec_save", "settings.sec_window", "settings.sec_typography", "settings.sec_spell", "settings.sec_editing", "settings.sec_extensions", "settings.sec_pdf", "settings.sec_html", "settings.sec_insert_image", "settings.sec_upload", "settings.sec_interface", "settings.sec_keybindings", "settings.sec_files", "settings.sec_paths",
    "settings.general", "settings.editor", "settings.markdown", "settings.export",
    "settings.image", "settings.appearance", "settings.advanced", "settings.language",
    "settings.language_note", "settings.restore_session", "settings.autosave", "settings.auto_hide_menu",
    "settings.confirm_exit", "settings.default_font", "settings.font_size", "settings.line_height",
    "settings.tab_width", "settings.auto_pair", "settings.smart_punct", "settings.spellcheck",
    "settings.spell_dict", "settings.spell_download", "settings.spell_language", "settings.spell_dict_missing",
    "spell.ignore", "spell.add_to_dictionary", "spell.no_suggestions", "settings.first_indent",
    "settings.code_line_numbers", "settings.extensions_title", "settings.inline_math", "settings.subscript",
    "settings.superscript", "settings.highlight", "settings.diagrams", "settings.callouts",
    "settings.export_folder", "settings.pdf_styles", "settings.img_relative", "settings.img_copy_folder",
    "settings.img_copy_hint", "settings.img_picgo", "settings.img_picgo_hint", "settings.theme",
    "settings.floating_toolbar", "settings.advanced_open_keys", "settings.advanced_reload_keys", "settings.advanced_open_themes",
    "settings.advanced_open_config", "settings.advanced_keys_hint", "settings.advanced_themes_hint", "settings.config_path",
    "settings.keybindings_path", "settings.themes_path", "qo.title", "qo.hint",
    "qo.no_results", "qo.empty_folder", "qo.files_indexed", "render.empty_doc",
    "render.new_paragraph", "render.footnotes", "render.contents", "render.table",
    "render.add_row", "render.del_row", "render.add_col", "render.del_col",
    "table.drag_col", "table.drag_row", "table.drag_col_width", "table.menu_insert_row_above",
    "table.menu_insert_row_below", "table.menu_delete_row", "table.menu_move_row_up", "table.menu_move_row_down",
    "table.menu_insert_col_left", "table.menu_insert_col_right", "table.menu_delete_col", "table.menu_move_col_left",
    "table.menu_move_col_right", "table.menu_align_left", "table.menu_align_center",
    "table.menu_align_right", "render.copy", "render.code_fold",
    "render.code_unfold", "render.code_folded", "render.width", "render.edit_source",
    "render.img_unavailable", "render.img_loading", "render.img_retrying",
    "render.img_retry", "msg.ready", "msg.opened", "msg.binary_file", "msg.file_renamed", "err.permission_denied", "err.not_found", "err.already_exists", "err.is_directory", "err.not_directory", "err.connection_refused", "err.timed_out", "err.network_unreachable", "err.dns_failed", "err.no_space", "err.read_only_fs", "err.broken_pipe",
    "msg.open_failed", "msg.file_too_large", "msg.loading_file",
    "msg.loading_reading", "msg.loading_decoding", "msg.loading_parsing",
    "msg.loading_cancelled", "msg.loader_stopped", "status.large_file",
    "msg.saved", "msg.save_failed", "msg.save_cancelled",
    "msg.dialog_unavailable", "dlg.save_as_encoding_title",
    "dlg.save_as_encoding_body", "dlg.encoding_keep",
    "msg.new_document", "msg.document_closed", "msg.copied", "msg.copy_failed",
    "msg.clipboard_unavailable", "msg.settings_saved", "msg.config_save_failed",
    "msg.renamed", "msg.rename_failed",
    "msg.deleted", "msg.create_failed", "msg.exported_html", "msg.export_html_failed",
    "msg.exported_pdf", "msg.export_pdf_failed", "msg.exported_pdf_no_cjk", "msg.pandoc_missing",
    "msg.export_pdf_cancelled", "msg.export_target_is_source", "msg.export_target_busy",
    "msg.pandoc_exported", "msg.pandoc_export_failed", "msg.pandoc_imported", "msg.pandoc_import_failed",
    "msg.spell_enabled", "msg.spell_disabled", "msg.smart_pasted", "msg.spell_downloading",
    "msg.spell_downloaded",
    "msg.spell_download_failed", "msg.spell_language_changed", "msg.table_no_row", "msg.click_edit_first",
    "msg.click_edit_heading", "msg.click_edit_quote", "msg.click_edit_table", "msg.click_edit_code",
    "msg.click_edit_math", "msg.replaced", "msg.draft_restored", "msg.picgo_uploaded", "msg.picgo_uploaded_unreferenced",
    "msg.picgo_failed", "msg.image_copy_failed", "msg.focus_on", "msg.focus_off", "msg.typewriter_on",
    "msg.typewriter_off", "msg.keys_reloaded", "msg.keys_created", "msg.open_failed_path", "msg.external_reloaded", "msg.external_changed",
    "msg.no_closed_file", "msg.link_blocked", "msg.link_target_missing",
    "file.print", "file.export_html_plain", "file.export_png", "file.export_previous", "fmt.image_url", "fmt.upload_all_images", "settings.html_images", "settings.html_images_embed", "settings.html_images_copy", "settings.html_images_keep", "settings.html_sanitize", "settings.pdf_page_size", "settings.pdf_margin", "settings.pdf_page_numbers", "settings.pdf_header", "settings.pdf_footer", "settings.img_uploader", "settings.img_uploader_picgo", "settings.img_uploader_custom", "settings.img_uploader_command", "msg.exported_png", "msg.export_png_failed", "msg.print_failed", "msg.print_failed_detail", "msg.no_previous_export", "msg.image_url_inserted", "msg.no_image_url_in_clipboard", "msg.image_url_checking", "msg.image_url_rejected", "msg.no_local_images", "msg.images_uploaded", "msg.images_upload_partial", "msg.unsupported_dropped_file",
    "para.task_list", "para.toc", "para.yaml_front_matter", "para.horizontal_rule",
    "fmt.highlight", "fmt.superscript", "fmt.subscript", "search.whole_word",
    "search.no_results", "search.hint", "search.previous", "search.next_match", "search.close",
    "status.sidebar_tip", "status.source_tip", "status.words_tip", "status.spell_tip",
    "sidebar.no_headings_match", "sidebar.no_files_match", "render.start_typing",
    "msg.delete_failed", "msg.drop_hint",
    "msg.config_corrupt", "msg.config_corrupt_no_backup", "table.insert_title",
    "table.size", "table.rows_incl_header", "table.custom", "table.rows",
    "table.columns", "table.insert_btn",
];

/// Traditional Chinese (zh-TW) text for every key in `ALL_KEYS`
/// (Taiwan wording: 檔案/儲存/設定/尋找/資料夾…). Coverage is
/// 100% and enforced by `traditional_chinese_full_coverage`; the
/// zh-CN fallback in `tr` only guards future keys added to `pair`
/// without a zh-TW entry (which that test then catches).
fn pair_tw(key: &str) -> Option<&'static str> {
    Some(match key {
        "menu.file" => "檔案",
        "menu.edit" => "編輯",
        "menu.paragraph" => "段落",
        "menu.format" => "格式",
        "menu.view" => "檢視",
        "menu.themes" => "主題",
        "menu.help" => "說明",
        "menu.insert" => "插入",
        "file.new" => "新增",
        "file.new_window" => "新增視窗",
        "file.open" => "開啟…",
        "file.open_folder" => "開啟資料夾…",
        "file.save" => "儲存",
        "file.save_as" => "另存新檔…",
        "file.export_html" => "匯出 HTML",
        "file.export_pdf" => "匯出 PDF",
        "file.export_pandoc" => "用 Pandoc 匯出",
        "file.import_pandoc" => "用 Pandoc 匯入",
        "file.settings" => "設定…",
        "file.close" => "關閉",
        "file.quick_open" => "快速開啟",
        "file.recent" => "最近檔案",
        "file.recent_none" => "（暫無最近檔案）",
        "file.recent_clear" => "清除最近檔案",
        "file.reopen_closed" => "重新開啟已關閉檔案",
        "edit.undo" => "復原",
        "edit.redo" => "重做",
        "edit.cut" => "剪下",
        "edit.copy" => "複製",
        "edit.copy_html" => "複製為 HTML",
        "edit.paste" => "貼上",
        "edit.copy_markdown" => "複製為 Markdown",
        "edit.find" => "尋找…",
        "edit.replace" => "取代…",
        "edit.select_all" => "全選",
        "para.heading" => "標題 {}",
        "para.paragraph" => "內文",
        "para.table" => "表格",
        "para.code_block" => "程式碼區塊",
        "para.quote" => "引言",
        "para.math_block" => "數學公式區塊",
        "para.ordered_list" => "有序清單",
        "para.unordered_list" => "無序清單",
        "para.task_list" => "待辦清單",
        "para.toc" => "目錄",
        "para.yaml_front_matter" => "YAML 前置資訊",
        "para.horizontal_rule" => "分隔線",
        "fmt.bold" => "粗體",
        "fmt.italic" => "斜體",
        "fmt.inline_code" => "行內程式碼",
        "fmt.strikethrough" => "刪除線",
        "fmt.link" => "超連結",
        "fmt.image" => "圖片…",
        "fmt.underline" => "底線",
        "fmt.clear_format" => "清除格式",
        "fmt.highlight" => "螢光標記",
        "fmt.superscript" => "上標",
        "fmt.subscript" => "下標",
        "view.sidebar" => "側邊欄",
        "view.preview" => "預覽（所見即所得）",
        "view.source" => "原始碼模式",
        "view.split" => "分割檢視",
        "view.zoom_in" => "放大",
        "view.zoom_out" => "縮小",
        "view.actual_size" => "實際大小",
        "view.code_line_numbers" => "程式碼區塊行號",
        "view.focus_mode" => "專注模式",
        "view.typewriter_mode" => "打字機模式",
        "view.quick_open" => "快速開啟",
        "view.floating_toolbar" => "浮動工具列",
        "view.file_search" => "在檔案中搜尋",
        "help.about" => "關於 OpenMD",
        "sidebar.files" => "檔案",
        "sidebar.outline" => "大綱",
        "sidebar.articles" => "文章",
        "sidebar.file_tree" => "檔案樹",
        "sidebar.search" => "搜尋",
        "sidebar.new_file" => "＋ 新增檔案",
        "sidebar.open_folder" => "開啟資料夾…",
        "sidebar.no_folder" => "未開啟資料夾。",
        "sidebar.no_folder_hint" => "使用「檔案 → 開啟資料夾」在此瀏覽資料夾。",
        "sidebar.no_headings" => "本文件沒有標題。",
        "sidebar.open_folder_first" => "請先開啟一個資料夾（檔案 → 開啟資料夾）。",
        "sidebar.only_markdown" => "只能開啟 Markdown/文字檔案。",
        "sidebar.search_in_files" => "在檔案中搜尋：",
        "sidebar.no_results" => "沒有相符結果。",
        "sidebar.matches" => "{} 個相符",
        "sidebar.search_button" => "搜尋",
        "sidebar.show_hidden" => "顯示隱藏檔案",
        "sidebar.filter" => "篩選：",
        "sidebar.rename" => "重新命名…",
        "sidebar.delete" => "刪除檔案",
        "status.sidebar" => "☰ 側邊欄",
        "status.source" => "</> 原始碼",
        "status.saved" => "已儲存",
        "status.file_deleted" => "⚠ 檔案已被外部刪除",
        "status.unsaved" => "● 未儲存",
        "status.words" => "{} 詞",
        "status.chars" => "{} 字元",
        "status.lines" => "{} 行",
        "status.read" => "閱讀約 {} 分鐘",
        "status.detail_title" => "字數統計",
        "status.detail_words" => "詞數：{}",
        "status.detail_chars" => "字元數：{}",
        "status.detail_chars_no_spaces" => "字元數（不含空格）：{}",
        "status.detail_lines" => "行數：{}",
        "status.detail_paragraphs" => "段落數：{}",
        "status.detail_headings" => "標題數：{}",
        "status.detail_reading" => "閱讀時間：約 {} 分鐘",
        "status.focus" => "專注",
        "status.typewriter" => "打字機",
        "status.spell_off" => "拼寫：關閉",
        "status.spell_no_dict" => "拼寫：無字典",
        "status.spell_ok" => "拼寫：{} ✓",
        "status.spell_loading" => "拼寫：{} …",
        "status.spell_errors" => "拼寫：{}：{} 個錯誤",
        "search.find" => "尋找：",
        "search.replace" => "取代：",
        "search.replace_btn" => "取代",
        "search.replace_all" => "全部取代",
        "search.case_sensitive" => "Aa 區分大小寫",
        "search.whole_word" => "全字比對",
        "search.no_results" => "無結果",
        "search.hint" => "在文件中尋找",
        "search.previous" => "上一個匹配（Shift+Enter）",
        "search.next_match" => "下一個匹配（Enter）",
        "search.close" => "關閉尋找（Esc）",
        "status.sidebar_tip" => "切換側邊欄",
        "status.source_tip" => "切換原始碼模式（Ctrl+/）",
        "status.words_tip" => "字數統計詳情",
        "status.spell_tip" => "切換拼寫檢查",
        "sidebar.no_headings_match" => "沒有符合篩選條件的標題。",
        "sidebar.no_files_match" => "沒有符合篩選條件的檔案。",
        "render.start_typing" => "開始輸入…",
        "msg.delete_failed" => "刪除失敗：{}",
        "msg.drop_hint" => "放開以開啟 / 插入",
        "dlg.draft_title" => "發現未儲存的草稿",
        "dlg.draft_body" => "本文件存在較新的未儲存草稿，是否還原？",
        "dlg.restore" => "還原草稿",
        "dlg.discard" => "捨棄草稿",
        "dlg.discard_all" => "全部捨棄",
        "dlg.discard_all_confirm" => "捨棄這份及其餘 {} 份草稿？此操作無法復原。",
        "dlg.later" => "稍後",
        "dlg.about_title" => "關於 OpenMD",
        "dlg.pandoc_missing_title" => "未安裝 Pandoc",
        "dlg.rename_title" => "重新命名檔案",
        "dlg.rename_btn" => "重新命名",
        "dlg.new_file_title" => "新增檔案",
        "dlg.new_file_label" => "檔名（位於目前資料夾）：",
        "dlg.create" => "建立",
        "dlg.delete_title" => "刪除檔案",
        "dlg.delete_body" => "刪除 {}？",
        "dlg.delete_btn" => "刪除",
        "dlg.cancel" => "取消",
        "dlg.save" => "儲存",
        "dlg.exit_title" => "有未儲存的修改",
        "dlg.exit_body" => "關閉前儲存修改嗎？",
        "dlg.new_body" => "新增文件前儲存修改嗎？",
        "dlg.close_body" => "關閉此文件前儲存修改嗎？",
        "dlg.open_body" => "開啟 {} 前儲存修改嗎？",
        "dlg.exit_discard" => "不儲存",
        "dlg.close" => "關閉",
        "dlg.external_title" => "檔案已在磁碟上變更",
        "dlg.external_body" => "{} 已在 OpenMD 之外被修改。重新從磁碟載入，還是保留你的版本？",
        "dlg.external_save_body" => "{} 自開啟後已在 OpenMD 之外被修改，覆寫儲存將捨棄外部修改。",
        "dlg.external_reload" => "從磁碟重新載入",
        "dlg.external_keep" => "保留我的內容",
        "dlg.external_overwrite" => "覆寫儲存",
        "dlg.link_title" => "開啟本機檔案？",
        "dlg.link_body" => "此連結指向文件資料夾之外的本機檔案，或可能包含主動內容的檔案類型：\n\n{}\n\n要開啟嗎？",
        "dlg.link_open" => "開啟",
        "dlg.encoding_title" => "編碼問題",
        "dlg.encoding_save_body" => "{} 存在編碼問題（{}）：OpenMD 可能已誤解碼，文字可能為亂碼。覆寫儲存將以 UTF-8 寫入目前顯示的文字並取代原始位元組，原文將無法復原。另存新檔可保留原檔案不動。",
        "dlg.encoding_overwrite_utf8" => "仍以 UTF-8 覆寫",
        "dlg.encoding_keep_original" => "按原編碼儲存（{}）",
        "msg.encoding_suspect" => "⚠ 編碼問題（{}），可能顯示亂碼。為保護原文已阻止原地儲存；請另存新檔，或確認覆寫。",
        "settings.title" => "設定",
        "settings.general" => "一般",
        "settings.editor" => "編輯器",
        "settings.markdown" => "Markdown",
        "settings.export" => "匯出",
        "settings.image" => "圖片",
        "settings.appearance" => "外觀",
        "settings.advanced" => "進階",
        "settings.language" => "語言",
        "settings.sec_startup" => "啟動",
        "settings.sec_save" => "儲存與還原",
        "settings.sec_window" => "視窗",
        "settings.sec_typography" => "排版",
        "settings.sec_spell" => "拼寫檢查",
        "settings.sec_editing" => "編輯",
        "settings.sec_extensions" => "擴充",
        "settings.sec_pdf" => "PDF",
        "settings.sec_html" => "HTML",
        "settings.sec_insert_image" => "插入圖片時",
        "settings.sec_upload" => "上傳",
        "settings.sec_interface" => "介面",
        "settings.sec_keybindings" => "快捷鍵",
        "settings.sec_files" => "主題與檔案",
        "settings.sec_paths" => "路徑",
        "settings.language_note" => "立即生效，並儲存到 config.json。",
        "settings.restore_session" => "啟動時還原上次開啟的文件",
        "settings.autosave" => "自動儲存（分鐘，0 表示關閉）",
        "settings.auto_hide_menu" => "自動隱藏選單列",
        "settings.confirm_exit" => "結束時有未儲存修改則確認",
        "settings.default_font" => "預設字型",
        "settings.font_size" => "字型大小",
        "settings.line_height" => "行高",
        "settings.tab_width" => "Tab 寬度",
        "settings.auto_pair" => "自動補全括號和引號",
        "settings.smart_punct" => "智慧標點",
        "settings.spellcheck" => "拼寫檢查",
        "settings.spell_dict" => "字典：{}",
        "settings.spell_download" => "下載字典",
        "spell.ignore" => "忽略",
        "spell.add_to_dictionary" => "加入字典",
        "spell.no_suggestions" => "無建議",
        "settings.first_indent" => "首行縮排",
        "settings.code_line_numbers" => "程式碼區塊顯示行號",
        "settings.extensions_title" => "Markdown 擴充（新安裝預設全部開啟）：",
        "settings.inline_math" => "行內數學 $...$",
        "settings.subscript" => "下標 ~...~",
        "settings.superscript" => "上標 ^...^",
        "settings.highlight" => "醒目提示 ==...==",
        "settings.diagrams" => "圖表（Mermaid / flow / sequence）",
        "settings.callouts" => "提示區塊（> [!NOTE]）",
        "settings.export_folder" => "匯出資料夾（留空為文件所在資料夾）",
        "settings.pdf_styles" => "PDF 匯出包含主題樣式",
        "settings.img_relative" => "盡可能使用相對路徑",
        "settings.img_copy_folder" => "複製圖片到資料夾：",
        "settings.img_picgo" => "插入時透過 PicGo 上傳圖片",
        "settings.theme" => "主題",
        "settings.floating_toolbar" => "選取文字時顯示浮動工具列",
        "settings.advanced_open_keys" => "開啟快捷鍵檔案（conf.user.json）",
        "settings.advanced_reload_keys" => "重新載入快捷鍵",
        "settings.advanced_open_themes" => "開啟使用者主題資料夾",
        "settings.advanced_open_config" => "開啟設定檔（config.json）",
        "settings.config_path" => "設定檔：",
        "settings.keybindings_path" => "快捷鍵檔案：",
        "settings.themes_path" => "主題資料夾：",
        "qo.title" => "快速開啟",
        "qo.no_results" => "沒有相符的檔案。",
        "qo.empty_folder" => "未開啟資料夾，請先開啟一個資料夾。",
        "qo.files_indexed" => "已索引 {} 個檔案",
        "render.new_paragraph" => "＋ 新增段落",
        "render.footnotes" => "註腳",
        "render.contents" => "目錄",
        "render.table" => "表格",
        "render.add_row" => "+ 列",
        "render.del_row" => "− 列",
        "render.add_col" => "+ 欄",
        "render.del_col" => "− 欄",
        "table.drag_col" => "拖曳以重排欄",
        "table.drag_row" => "拖曳以重排列",
        "table.drag_col_width" => "拖曳以調整欄寬",
        "table.menu_insert_row_above" => "在上方插入列",
        "table.menu_insert_row_below" => "在下方插入列",
        "table.menu_delete_row" => "刪除列",
        "table.menu_move_row_up" => "上移列",
        "table.menu_move_row_down" => "下移列",
        "table.menu_insert_col_left" => "在左側插入欄",
        "table.menu_insert_col_right" => "在右側插入欄",
        "table.menu_delete_col" => "刪除欄",
        "table.menu_move_col_left" => "左移欄",
        "table.menu_move_col_right" => "右移欄",
        "table.menu_align_left" => "欄靠左對齊",
        "table.menu_align_center" => "欄置中對齊",
        "table.menu_align_right" => "欄靠右對齊",
        "render.copy" => "複製",
        "render.code_fold" => "摺疊程式碼區塊",
        "render.code_unfold" => "展開程式碼區塊",
        "render.code_folded" => "… 已隱藏 {} 列",
        "render.width" => "寬度：",
        "render.edit_source" => "編輯原始碼",
        "render.img_unavailable" => "[圖片無法使用：{}]",
        "render.img_loading" => "[正在載入圖片：{}…]",
        "render.img_retrying" => "[圖片載入失敗，正在重試：{}…]",
        "render.img_retry" => "重試",
        "msg.ready" => "就緒",
        "msg.config_corrupt" => "設定檔損壞，已使用預設設定，原檔備份至 {}",
        "msg.config_corrupt_no_backup" => "設定檔損壞且無法備份：{}",
        "table.insert_title" => "新增表格",
        "table.size" => "{} 行 × {} 欄",
        "table.rows_incl_header" => "行數含表頭",
        "table.custom" => "自訂：",
        "table.rows" => "行數",
        "table.columns" => "欄數",
        "table.insert_btn" => "新增",
        "msg.opened" => "已開啟 {}",
        "err.permission_denied" => "權限不足",
        "err.not_found" => "檔案不存在",
        "err.already_exists" => "已存在",
        "err.is_directory" => "是目錄",
        "err.not_directory" => "不是目錄",
        "err.connection_refused" => "連線被拒絕",
        "err.timed_out" => "逾時",
        "err.network_unreachable" => "網路不可達",
        "err.dns_failed" => "DNS 解析失敗",
        "err.no_space" => "磁碟空間不足",
        "err.read_only_fs" => "唯讀檔案系統",
        "err.broken_pipe" => "管線已中斷",
        "msg.binary_file" => "{} 看起來是二進位檔案而非文字，未開啟",
        "msg.file_renamed" => "檔案已被外部重新命名，現編輯 {}",
        "msg.saved" => "已儲存 {}",
        "msg.save_cancelled" => "已取消儲存",
        "msg.dialog_unavailable" => "檔案對話框不可用（缺少桌面入口？），未開啟或儲存任何內容",
        "dlg.save_as_encoding_title" => "另存新檔編碼",
        "dlg.save_as_encoding_body" => "本文件為 {} 編碼。請選擇新檔案的編碼：",
        "dlg.encoding_keep" => "沿用 {}",
        "msg.new_document" => "新增文件",
        "msg.document_closed" => "文件已關閉",
        "msg.copied" => "已複製到剪貼簿",
        "msg.settings_saved" => "設定已儲存",
        "msg.config_save_failed" => "無法儲存設定：{}",
        "msg.renamed" => "已重新命名",
        "msg.deleted" => "已刪除",
        "msg.exported_html" => "已匯出 HTML 到 {}",
        "msg.exported_pdf" => "已匯出 PDF 到 {}",
        "msg.pandoc_exported" => "已匯出 {} 到 {}",
        "msg.pandoc_imported" => "已匯入 {} 到 {}",
        "msg.replaced" => "已取代 {} 處",
        "msg.draft_restored" => "草稿已還原",
        "msg.focus_on" => "專注模式已開啟",
        "msg.focus_off" => "專注模式已關閉",
        "msg.typewriter_on" => "打字機模式已開啟",
        "msg.typewriter_off" => "打字機模式已關閉",
        "msg.keys_reloaded" => "快捷鍵已重新載入",
        "para.not_in_v4" => "（v4 未實作）",
        "help.check_updates" => "檢查更新…",
        "help.md_reference" => "Markdown 參考",
        "sidebar.search_hint" => "搜尋目前資料夾（含子資料夾）內全部 Markdown 檔案，遵守 .gitignore。點選結果開啟檔案。",
        "dlg.about_body1" => "一款 Typora 風格的所見即所得 Markdown 編輯器，以 Rust 與 egui 編寫。",
        "dlg.about_body2" => "MIT 開源授權。從零編寫，不含 Typora 程式碼或資源。",
        "dlg.about_body3" => "功能：即時編輯、原始碼/分割檢視、檔案樹、大綱、主題、HTML/PDF 匯出。",
        "dlg.pandoc_missing_body" => "匯出 Word / OpenOffice / EPUB / LaTeX / MediaWiki 與匯入其他格式需要 Pandoc ≥ 2.0。\n\n請先安裝，再重試：\n• Ubuntu / Debian：sudo apt install pandoc\n• macOS：brew install pandoc\n• Windows：choco install pandoc\n• 或從 https://pandoc.org/installing.html 下載",
        "settings.img_copy_hint" => "留空表示圖片保留原處。設定後，插入的圖片會複製到該資料夾（相對於文件），並在 YAML 中記錄為 typora-copy-images-to。",
        "settings.img_picgo_hint" => "PicGo 必須正在執行（http://127.0.0.1:36677），否則保留本機路徑。",
        "settings.advanced_keys_hint" => "編輯 conf.user.json 可依命令名稱重新對應快捷鍵；重新載入或重新啟動後生效。",
        "settings.advanced_themes_hint" => "把 .css token 主題放進主題資料夾，它們會出現在主題選單中。base.user.css 覆蓋全部主題；<主題名稱>.user.css 只覆蓋該主題。",
        "qo.hint" => "輸入以篩選目前資料夾（含子資料夾）中的檔案，按 Enter 開啟第一個相符項目。",
        "render.empty_doc" => "空文件——在原始碼模式（Ctrl+/）中輸入，或點選下方的「新增段落」按鈕。",
        "msg.open_failed" => "無法開啟 {}：{}",
        "msg.file_too_large" => "無法開啟 {}：{} 超過 {} 上限",
        "msg.loading_file" => "正在開啟 {}（{}）…",
        "msg.loading_reading" => "讀取中",
        "msg.loading_decoding" => "解碼中",
        "msg.loading_parsing" => "正在解析",
        "msg.loading_cancelled" => "已取消開啟",
        "msg.loader_stopped" => "背景載入意外停止",
        "status.large_file" => "大型檔案 · {}",
        "msg.save_failed" => "儲存失敗：{}",
        "msg.copy_failed" => "複製失敗：{}",
        "msg.clipboard_unavailable" => "剪貼簿無法使用：{}",
        "msg.rename_failed" => "重新命名失敗：{}",
        "msg.create_failed" => "建立失敗：{}",
        "msg.export_html_failed" => "HTML 匯出失敗：{}",
        "msg.export_pdf_failed" => "PDF 匯出失敗：{}",
        "msg.export_pdf_cancelled" => "已取消 PDF 匯出",
        "msg.export_target_is_source" => "匯出目標就是來源文件本身——請選擇其他檔案",
        "msg.export_target_busy" => "另一個匯出正在寫入 {}",
        "msg.exported_pdf_no_cjk" => "已匯出 PDF 到 {}（未找到 CJK 字型：中文可能無法顯示）",
        "msg.pandoc_missing" => "未安裝 Pandoc——請查看安裝說明",
        "msg.pandoc_export_failed" => "Pandoc 匯出失敗：{}",
        "msg.pandoc_import_failed" => "Pandoc 匯入失敗：{}",
        "msg.spell_enabled" => "拼寫檢查已開啟",
        "msg.spell_disabled" => "拼寫檢查已關閉",
        "msg.smart_pasted" => "已貼上為 Markdown",
        "msg.spell_downloading" => "正在下載詞典…",
        "msg.spell_downloaded" => "字典已下載",
        "msg.spell_download_failed" => "字典下載失敗：{}",
        "msg.table_no_row" => "游標在表頭上——沒有可刪除的列",
        "msg.click_edit_first" => "請先點選一個段落進行編輯，再使用格式。",
        "msg.click_edit_heading" => "請先點選一個段落進行編輯，再選擇標題層級。",
        "msg.click_edit_quote" => "請先點選一個段落進行編輯，再引用。",
        "msg.click_edit_table" => "請先點選一個段落進行編輯，再插入表格。",
        "msg.click_edit_code" => "請先點選一個段落進行編輯，再插入程式碼區塊。",
        "msg.click_edit_math" => "請先點選一個段落進行編輯，再插入數學公式區塊。",
        "msg.picgo_uploaded" => "已透過 PicGo 上傳圖片",
        "msg.picgo_uploaded_unreferenced" => "圖片已上傳，但引用已被改動，保留本地路徑。URL：{}",
        "msg.image_copy_failed" => "無法複製圖片到資料夾（保留原路徑）：{}",
        "msg.picgo_failed" => "PicGo 上傳失敗（保留本機路徑）：{}",
        "msg.keys_created" => "快捷鍵檔案已建立：{}",
        "msg.open_failed_path" => "無法開啟 {}：{}",
        "msg.external_reloaded" => "已重新載入 {}（磁碟上已變更）",
        "msg.external_changed" => "{} 在磁碟上已變更",
        "msg.no_closed_file" => "沒有可重新開啟的已關閉檔案",
        "msg.link_blocked" => "已阻止不安全的連結：{}",
        "msg.link_target_missing" => "連結目標不存在",
        "status.spell_missing_lang" => "拼寫：{}（無字典）",
        "dlg.untitled_draft_body" => "發現一份未儲存的未命名草稿，是否還原？若已有文件開啟，草稿將在新視窗中開啟，目前文件不受影響。",
        "dlg.draft_more" => "（之後還有 {} 份草稿待處理。）",
        "settings.spell_language" => "拼寫檢查語言",
        "settings.spell_dict_missing" => "未找到可用的 {} 字典——拼寫檢查已暫停。請將 Hunspell 字典（.aff + .dic）安裝到系統 hunspell 目錄或 OpenMD 設定目錄的 dictionaries 子目錄，或選擇其他語言。",
        "msg.spell_language_changed" => "拼寫檢查語言：{}",
        "file.print" => "列印…",
        "file.export_html_plain" => "匯出 HTML（無樣式）",
        "file.export_png" => "匯出 PNG",
        "file.export_previous" => "依上次設定匯出",
        "fmt.image_url" => "從剪貼簿 URL 插入圖片",
        "fmt.upload_all_images" => "上傳全部本機圖片",
        "settings.html_images" => "HTML 匯出本機圖片",
        "settings.html_images_embed" => "內嵌（data URI）",
        "settings.html_images_copy" => "複製到 assets 資料夾",
        "settings.html_images_keep" => "保留路徑（重寫相對路徑）",
        "settings.html_sanitize" => "匯出時淨化 Raw HTML（關 = 原樣透傳）",
        "settings.pdf_page_size" => "PDF 紙張",
        "settings.pdf_margin" => "PDF 邊距（mm）",
        "settings.pdf_page_numbers" => "PDF 頁碼",
        "settings.pdf_header" => "PDF 頁首（{title} {page} {pages}）",
        "settings.pdf_footer" => "PDF 頁尾（{title} {page} {pages}）",
        "settings.img_uploader" => "圖片上傳器",
        "settings.img_uploader_picgo" => "PicGo 上傳器",
        "settings.img_uploader_custom" => "自訂命令",
        "settings.img_uploader_command" => "上傳命令（{path} = 圖片路徑；輸出 URL）",
        "msg.exported_png" => "已匯出 PNG 到 {}",
        "msg.export_png_failed" => "PNG 匯出失敗：{}",
        "msg.print_failed" => "列印失敗",
        "msg.print_failed_detail" => "列印失敗：{}",
        "msg.no_previous_export" => "尚無上次匯出紀錄",
        "msg.image_url_inserted" => "已插入圖片 URL",
        "msg.no_image_url_in_clipboard" => "剪貼簿中沒有圖片 URL",
        "msg.image_url_checking" => "正在檢查圖片 URL…",
        "msg.image_url_rejected" => "未插入圖片 URL：{}",
        "msg.no_local_images" => "沒有可上傳的本機圖片",
        "msg.images_uploaded" => "已上傳 {} 張圖片",
        "msg.images_upload_partial" => "已上傳 {} 張圖片；失敗：{}",
        "msg.unsupported_dropped_file" => "不支援拖入的檔案：.{}",
        _ => return None,
    })
}

/// Translate `key` for `lang`. An unknown key returns the key
/// itself, so a missing entry is visible rather than silently blank.
pub fn tr(lang: Lang, key: &str) -> String {
    if lang == Lang::ZhTw {
        if let Some(tw) = pair_tw(key) {
            return tw.to_string();
        }
    }
    match pair(key) {
        Some((en, zh)) => match lang {
            Lang::En => en.to_string(),
            Lang::ZhCn | Lang::ZhTw => zh.to_string(),
        },
        None => key.to_string(),
    }
}

/// Translate `key` for `lang`, substituting `{}` placeholders in order.
pub fn tr_fmt(lang: Lang, key: &str, args: &[&str]) -> String {
    let mut out = tr(lang, key);
    for arg in args {
        match out.find("{}") {
            Some(pos) => out.replace_range(pos..pos + 2, arg),
            None => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_languages_load_and_differ() {
        // Every key used by the app must exist in both languages and
        // must not be empty.
        for key in [
            "menu.file", "menu.edit", "menu.view", "menu.themes", "menu.help",
            "file.new", "file.open", "file.save", "file.settings",
            "edit.undo", "edit.find", "edit.replace",
            "para.heading", "fmt.bold", "fmt.italic", "fmt.link",
            "view.focus_mode", "view.typewriter_mode", "view.quick_open",
            "sidebar.files", "sidebar.outline", "sidebar.search",
            "sidebar.no_folder", "sidebar.search_hint",
            "status.saved", "status.unsaved", "status.words",
            "search.find", "search.replace",
            "dlg.draft_title", "dlg.about_title", "dlg.delete_body",
            "settings.title", "settings.general", "settings.editor",
            "settings.markdown", "settings.export", "settings.image",
            "settings.appearance", "settings.advanced", "settings.language",
            "qo.title", "qo.hint", "qo.no_results",
            "render.empty_doc", "render.table", "render.footnotes",
            "table.drag_col", "table.drag_row", "table.drag_col_width",
            "table.menu_insert_row_above", "table.menu_insert_row_below",
            "table.menu_delete_row", "table.menu_move_row_up",
            "table.menu_move_row_down", "table.menu_insert_col_left",
            "table.menu_insert_col_right", "table.menu_delete_col",
            "table.menu_move_col_left", "table.menu_move_col_right",
            "msg.ready", "msg.saved", "msg.focus_on",
            "file.export_pandoc", "file.import_pandoc",
            "dlg.pandoc_missing_title", "dlg.pandoc_missing_body",
            "msg.pandoc_missing", "msg.pandoc_exported", "msg.pandoc_imported",
            "status.spell_off", "status.spell_no_dict", "status.spell_ok",
            "status.spell_loading", "status.spell_errors", "settings.spellcheck",
            "settings.spell_dict", "settings.spell_download",
            "spell.ignore", "spell.no_suggestions", "spell.add_to_dictionary",
            "msg.spell_enabled", "msg.spell_disabled",
            "msg.spell_downloaded", "msg.spell_download_failed",
            "msg.table_no_row",
            "search.no_results", "search.hint", "search.previous",
            "search.next_match", "search.close", "status.sidebar_tip",
            "status.source_tip", "status.words_tip", "status.spell_tip",
            "sidebar.no_headings_match", "sidebar.no_files_match",
            "render.start_typing", "msg.delete_failed", "msg.drop_hint",
        ] {
            let en = tr(Lang::En, key);
            let zh = tr(Lang::ZhCn, key);
            assert!(!en.is_empty(), "empty English for {}", key);
            assert!(!zh.is_empty(), "empty Chinese for {}", key);
            assert_ne!(en, key, "missing English entry for {}", key);
            assert_ne!(zh, key, "missing Chinese entry for {}", key);
        }
        // Menu text really changes between languages.
        assert_ne!(tr(Lang::En, "menu.file"), tr(Lang::ZhCn, "menu.file"));
        assert_eq!(tr(Lang::ZhCn, "menu.file"), "文件");
        assert_eq!(tr(Lang::En, "settings.title"), "Settings");
        assert_eq!(tr(Lang::ZhCn, "settings.title"), "设置");
    }

    #[test]
    fn tr_fmt_substitutes_placeholders() {
        assert_eq!(tr_fmt(Lang::En, "msg.saved", &["a.md"]), "Saved a.md");
        assert_eq!(tr_fmt(Lang::ZhCn, "msg.saved", &["a.md"]), "已保存 a.md");
        assert_eq!(
            tr_fmt(Lang::ZhCn, "dlg.delete_body", &["x.md"]),
            "删除 x.md？"
        );
    }

    #[test]
    fn traditional_chinese_main_strings() {
        // Menus/settings really are Traditional, not Simplified.
        assert_eq!(tr(Lang::ZhTw, "menu.file"), "檔案");
        assert_eq!(tr(Lang::ZhTw, "menu.edit"), "編輯");
        assert_eq!(tr(Lang::ZhTw, "file.save"), "儲存");
        assert_eq!(tr(Lang::ZhTw, "settings.title"), "設定");
        assert_eq!(tr(Lang::ZhTw, "search.case_sensitive"), "Aa 區分大小寫");
        // Long dialog bodies are translated too (v10: full coverage).
        assert_ne!(tr(Lang::ZhTw, "dlg.about_body1"), tr(Lang::ZhCn, "dlg.about_body1"));
        assert_ne!(tr(Lang::ZhTw, "dlg.about_body1"), "dlg.about_body1");
    }

    #[test]
    fn traditional_chinese_full_coverage() {
        // Keys whose zh-TW text is legitimately identical to zh-CN:
        // the same word written with the same characters in Taiwan
        // （段落/格式/重做/表格/清除格式/放大/行/取消/行高/忽略）, or a
        // proper noun ("Markdown"). Everything else must differ, so
        // a Simplified string can never slip in as a "translation".
        const IDENTICAL_OK: &[&str] = &[
            "menu.paragraph",   // 段落
            "menu.format",      // 格式
            "menu.insert",      // 插入
            "err.already_exists", // 已存在
            "edit.redo",        // 重做
            "para.table",       // 表格
            "fmt.clear_format", // 清除格式
            "view.zoom_in",     // 放大
            "status.lines",     // {} 行
            "dlg.cancel",       // 取消
            "settings.markdown", // Markdown (proper noun)
            "settings.line_height", // 行高
            "spell.ignore",     // 忽略
            "render.table",     // 表格
            "settings.sec_typography", // 排版
            "settings.sec_pdf",        // PDF (proper noun)
            "settings.sec_html",       // HTML (proper noun)
            "sidebar.articles",        // 文章
        ];
        assert!(!ALL_KEYS.is_empty());
        let mut covered = 0usize;
        for key in ALL_KEYS {
            let (en, zh) = pair(key).unwrap_or_else(|| panic!("ALL_KEYS key missing in pair(): {key}"));
            let tw = pair_tw(key)
                .unwrap_or_else(|| panic!("zh-TW missing for {key} (coverage must stay 100%)"));
            covered += 1;
            assert!(!en.is_empty() && !zh.is_empty() && !tw.is_empty(), "empty text for {key}");
            if !IDENTICAL_OK.contains(key) {
                assert_ne!(tw, zh, "zh-TW equals zh-CN for {key}: {tw:?}");
            }
            // Placeholder counts must agree across all three languages.
            let count = |s: &str| s.matches("{}").count();
            assert_eq!(count(en), count(zh), "placeholder mismatch en/zh-CN for {key}");
            assert_eq!(count(en), count(tw), "placeholder mismatch en/zh-TW for {key}");
        }
        assert_eq!(covered, ALL_KEYS.len(), "zh-TW coverage must be 100%");
    }

    /// Keys declared in a `"key" =>` match section of this file.
    fn declared_keys(section: &str) -> Vec<String> {
        let mut out = Vec::new();
        for line in section.lines() {
            let line = line.trim_start();
            if let Some(rest) = line.strip_prefix('"') {
                if let Some(end) = rest.find('"') {
                    let key = &rest[..end];
                    if key.contains('.') && rest[end..].starts_with("\" =>") {
                        out.push(key.to_string());
                    }
                }
            }
        }
        out
    }

    #[test]
    fn i18n_coverage_is_bidirectional() {
        // The old test only walked ALL_KEYS -> translations, so a
        // translation added without an ALL_KEYS entry (or a key
        // used in code but never declared) slipped through. Parse
        // this file's own match arms and compare sets both ways,
        // and scan the UI sources for keys they look up.
        let src = include_str!("i18n.rs");
        let pair_section = src
            .split("pub const ALL_KEYS")
            .next()
            .expect("pair section");
        let tw_section = src
            .split("fn pair_tw")
            .nth(1)
            .expect("pair_tw section")
            .split("pub fn tr(")
            .next()
            .expect("pair_tw body");
        let all: std::collections::HashSet<&str> = ALL_KEYS.iter().copied().collect();
        assert_eq!(all.len(), ALL_KEYS.len(), "duplicate ALL_KEYS entries");
        for (name, section) in [("pair", pair_section), ("pair_tw", tw_section)] {
            let declared = declared_keys(section);
            let set: std::collections::HashSet<&str> =
                declared.iter().map(|s| s.as_str()).collect();
            assert_eq!(set.len(), declared.len(), "duplicate keys in {name}");
            assert_eq!(
                set, all,
                "{name} keys and ALL_KEYS differ: only in {name}: {:?}, only in ALL_KEYS: {:?}",
                set.difference(&all).collect::<Vec<_>>(),
                all.difference(&set).collect::<Vec<_>>()
            );
        }
        // Every key the UI code looks up must be declared.
        let ui_sources = [
            include_str!("app.rs"),
            include_str!("render.rs"),
            include_str!("menus.rs"),
            include_str!("sidebar.rs"),
        ];
        for ui in ui_sources {
            for (i, _) in ui.match_indices("\"") {
                let rest = &ui[i + 1..];
                let Some(end) = rest.find('"') else { continue };
                let key = &rest[..end];
                // Only dotted lowercase keys in lookup position:
                // preceded by `("` of t/tr/tr_fmt/tf calls is hard
                // to prove textually, so require the key shape and
                // a known prefix instead.
                let known_prefix = [
                    "menu.", "file.", "edit.", "para.", "fmt.", "view.",
                    "help.", "sidebar.", "status.", "search.", "dlg.",
                    "settings.", "qo.", "render.", "table.", "msg.",
                    "spell.",
                ]
                .iter()
                .any(|p| key.starts_with(p));
                if known_prefix
                    && key
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c == '.' || c == '_')
                    && !all.contains(key)
                {
                    panic!("UI code uses undeclared i18n key: {key}");
                }
            }
        }
    }

    #[test]
    fn lang_code_roundtrips() {
        assert_eq!(Lang::from_code("en"), Lang::En);
        assert_eq!(Lang::from_code("zh-CN"), Lang::ZhCn);
        assert_eq!(Lang::from_code("zh"), Lang::ZhCn);
        assert_eq!(Lang::from_code("zh-TW"), Lang::ZhTw);
        assert_eq!(Lang::from_code("zh_HK"), Lang::ZhTw);
        assert_eq!(Lang::ZhTw.code(), "zh-TW");
        assert_eq!(Lang::from_code("fr"), Lang::En);
        assert_eq!(Lang::from_code(""), Lang::En);
        assert_eq!(Lang::ZhCn.code(), "zh-CN");
    }

    #[test]
    fn detect_system_lang_reads_locale_vars() {
        // Env is process-global: serialize against other
        // env-mutating tests (see util::ENV_TEST_LOCK).
        let _env_guard = crate::util::ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Save and restore the environment around the test.
        let saved: Vec<(String, Option<String>)> = ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .map(|k| (k.to_string(), std::env::var(k).ok()))
            .collect();
        for k in ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
            std::env::remove_var(k);
        }
        assert_eq!(detect_system_lang(), Lang::En);
        std::env::set_var("LANG", "zh_CN.UTF-8");
        assert_eq!(detect_system_lang(), Lang::ZhCn);
        std::env::set_var("LANG", "en_US.UTF-8");
        assert_eq!(detect_system_lang(), Lang::En);
        std::env::set_var("LANGUAGE", "zh_TW:en");
        assert_eq!(detect_system_lang(), Lang::ZhTw);
        std::env::set_var("LANGUAGE", "zh_HK.UTF-8");
        assert_eq!(detect_system_lang(), Lang::ZhTw);
        std::env::set_var("LC_ALL", "de_DE.UTF-8");
        std::env::remove_var("LANGUAGE");
        assert_eq!(detect_system_lang(), Lang::En);
        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(&k, val),
                None => std::env::remove_var(&k),
            }
        }
    }
}
