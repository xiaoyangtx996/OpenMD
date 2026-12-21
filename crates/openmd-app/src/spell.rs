//! Spellcheck (Typora §3.4): Hunspell dictionaries, multilingual.
//! The real Hunspell engine reads the standard `.aff`/`.dic`
//! format. libhunspell is loaded at runtime with dlopen (v11) —
//! it is NOT a link-time dependency, so the binary starts (GUI
//! and headless export alike) on machines without libhunspell;
//! spellcheck then simply reports itself unavailable with the
//! reason in `error`, shown in Settings. Set
//! `OPENMD_HUNSPELL_LIB=/path/to/libhunspell.so` to load a
//! specific copy (also how the missing-library path is tested).
//!
//! Dictionaries are discovered automatically: the user folder
//! (`dictionaries/` in the platform config directory), then `/usr/share/hunspell`,
//! `/usr/share/myspell` and `/usr/local/share/hunspell` — any
//! `<lang>.aff` with a matching `<lang>.dic` (e.g. `de_DE`,
//! `fr_FR`) becomes selectable in Settings → Editor, and the choice
//! persists as `spell_language` in config.json. The English
//! dictionary is also vendored in the repo (LibreOffice `en_US`,
//! MPL-2.0, the same source as the Ubuntu `hunspell-en-us`
//! package) so spellcheck works with no system package: on first
//! use it is installed into the user folder. The Download button
//! fetches the *selected* language's files from LibreOffice (via
//! ureq, no external `curl` process); downloadable languages are
//! listed in Settings even before they are installed.
//!
//! A selected language whose dictionary is missing or unreadable
//! does not crash or flag every word: the checker reports
//! `available() == false` with an `error` reason, and the status
//! bar / settings say so.
//!
//! "Add to dictionary" and Ignore persist to plain word-list files
//! in the dictionary folder, per language so languages never mix:
//! en_US keeps the historical `user.dic` / `ignored.txt`, other
//! languages use `user.<lang>.dic` / `ignored.<lang>.txt`. They are
//! consulted before the Hunspell engine, so they survive restarts
//! without needing Hunspell's `add_dic`.

use openmd_markdown::Block;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Vendored built-in English dictionary (LibreOffice en_US).
const VENDORED_AFF: &[u8] = include_bytes!("../dictionaries/en_US.aff");
const VENDORED_DIC: &[u8] = include_bytes!("../dictionaries/en_US.dic");

/// Default spellcheck language (also the vendored dictionary).
pub const DEFAULT_SPELL_LANGUAGE: &str = "en_US";
/// Where dictionaries are downloaded to (and where the vendored one is
/// installed on first use).
pub fn dict_dir() -> PathBuf {
    crate::config::config_dir().join("dictionaries")
}

/// Legacy (pre-v12) dictionary folder, searched as a compat
/// fallback when migration could not copy it into [`dict_dir`].
fn legacy_dict_dir() -> Option<PathBuf> {
    crate::config::legacy_config_dir().map(|d| d.join("dictionaries"))
}
/// Remote source of dictionaries (LibreOffice dictionaries repo).
pub const DICT_BASE_URL: &str =
    "https://raw.githubusercontent.com/LibreOffice/dictionaries/master";

/// Languages offered for download in Settings (stem -> remote
/// `dir/stem` inside the LibreOffice dictionaries repo, whose
/// layout is irregular: German is `de/de_DE_frami`, French is
/// `fr_FR/fr`, …). Any other valid stem is still attempted via
/// the candidate paths in [`dictionary_download_candidates`].
pub const DOWNLOADABLE_DICTIONARIES: &[(&str, &str)] = &[
    ("en_US", "en/en_US"),
    ("en_GB", "en/en_GB"),
    ("en_CA", "en/en_CA"),
    ("en_AU", "en/en_AU"),
    ("de_DE", "de/de_DE_frami"),
    ("de_AT", "de/de_AT_frami"),
    ("de_CH", "de/de_CH_frami"),
    ("fr_FR", "fr_FR/fr"),
    ("es_ES", "es/es_ES"),
    ("es_MX", "es/es_MX"),
    ("it_IT", "it_IT/it_IT"),
    ("pt_BR", "pt_BR/pt_BR"),
    ("pt_PT", "pt_PT/pt_PT"),
    ("nl_NL", "nl_NL/nl_NL"),
    ("pl_PL", "pl_PL/pl_PL"),
    ("ru_RU", "ru_RU/ru_RU"),
    ("uk_UA", "uk_UA/uk_UA"),
    ("cs_CZ", "cs_CZ/cs_CZ"),
    ("da_DK", "da_DK/da_DK"),
    ("sv_SE", "sv_SE/sv_SE"),
    ("nb_NO", "no/nb_NO"),
    ("nn_NO", "no/nn_NO"),
    ("fi_FI", "fi_FI/fi_FI"),
    ("hu_HU", "hu_HU/hu_HU"),
    ("el_GR", "el_GR/el_GR"),
    ("tr_TR", "tr_TR/tr_TR"),
    ("id_ID", "id_ID/id_ID"),
    ("vi_VN", "vi_VN/vi_VN"),
    ("ro_RO", "ro_RO/ro_RO"),
    ("sk_SK", "sk_SK/sk_SK"),
    ("sl_SI", "sl_SI/sl_SI"),
    ("hr_HR", "hr_HR/hr_HR"),
    ("bg_BG", "bg_BG/bg_BG"),
    ("lt_LT", "lt_LT/lt_LT"),
    ("lv_LV", "lv_LV/lv_LV"),
    ("et_EE", "et_EE/et_EE"),
    ("ca_ES", "ca_ES/ca_ES"),
    ("gl_ES", "gl_ES/gl_ES"),
    ("af_ZA", "af_ZA/af_ZA"),
    ("he_IL", "he_IL/he_IL"),
    ("ar_EG", "ar_EG/ar_EG"),
    ("fa_IR", "fa_IR/fa_IR"),
    ("hi_IN", "hi_IN/hi_IN"),
    ("th_TH", "th_TH/th_TH"),
    // In Typora's spell list (D-69) but not previously
    // offered; the generic candidate paths in
    // `dictionary_download_candidates` are tried too, and a
    // failed download leaves the honest missing-dictionary
    // state rather than a dead control.
    ("ms_MY", "ms_MY/ms_MY"),
    ("ko_KR", "ko_KR/ko_KR"),
    ("zh_CN", "zh_CN/zh_CN"),
    ("ja_JP", "ja_JP/ja_JP"),
];

/// Stems offered for download (Settings language list).
pub fn downloadable_languages() -> Vec<&'static str> {
    DOWNLOADABLE_DICTIONARIES.iter().map(|(s, _)| *s).collect()
}

/// Typora's spell-check language list, in Typora's order
/// (D-69, measured R8 from the open dropdown, top and
/// scrolled-to-bottom): English (US)/(UK) first, then its
/// own sequence — not alphabetical (Limba Română before
/// Nederlands before Magyar; فارسی before العربية;
/// 한국어/中文/日本語/עברית last). The Settings picker
/// shows exactly these after 自动检测语言 / 不使用拼写检查 /
/// separator; installed dictionaries outside the list are
/// appended after it.
pub const TYPORA_SPELL_LANGUAGES: &[&str] = &[
    "en_US", "en_GB", "cs_CZ", "da_DK", "de_DE", "es_ES", "el_GR", "fr_FR", "gl_ES",
    "hr_HR", "it_IT", "ro_RO", "nl_NL", "hu_HU", "ms_MY", "pl_PL", "pt_BR", "pt_PT",
    "ru_RU", "de_CH", "sk_SK", "sl_SI", "sv_SE", "vi_VN", "tr_TR", "uk_UA", "fa_IR",
    "ar_EG", "ko_KR", "zh_CN", "ja_JP", "he_IL",
];

/// Human language name for a dictionary stem (D-69):
/// Typora's spell picker lists language names ("English
/// (US)", "Čeština", …), not locale codes. Unknown stems
/// (a user-dropped dictionary) fall back to the stem
/// itself so they stay identifiable.
pub fn language_display_name(code: &str) -> String {
    let name = match code {
        "en_US" => "English (US)",
        "en_GB" => "English (UK)",
        "en_CA" => "English (Canada)",
        "en_AU" => "English (Australia)",
        "af_ZA" => "Afrikaans",
        "ar_EG" => "العربية",
        "bg_BG" => "Български",
        "ca_ES" => "Català",
        "cs_CZ" => "Čeština",
        "da_DK" => "Dansk",
        "de_DE" => "Deutsch",
        "de_AT" => "Deutsch (Österreich)",
        "de_CH" => "Schweizerdeutsch",
        "el_GR" => "Ελληνικά",
        "es_ES" => "Español",
        "es_MX" => "Español (México)",
        "et_EE" => "Eesti",
        "fa_IR" => "فارسی",
        "fi_FI" => "Suomi",
        "fr_FR" => "Français",
        "gl_ES" => "Galego",
        "he_IL" => "עברית",
        "hi_IN" => "हिन्दी",
        "hr_HR" => "Hrvatski",
        "hu_HU" => "Magyar",
        "id_ID" => "Bahasa Indonesia",
        "it_IT" => "Italiano",
        "lt_LT" => "Lietuvių",
        "lv_LV" => "Latviešu",
        "nb_NO" => "Bokmål",
        "nl_NL" => "Nederlands",
        "nn_NO" => "Nynorsk",
        "pl_PL" => "Polski",
        "pt_BR" => "Português (Brasil)",
        "pt_PT" => "Português (Portugal)",
        "ro_RO" => "Limba Română",
        "ms_MY" => "Orang Melayu",
        "ko_KR" => "한국어",
        "zh_CN" => "中文",
        "ja_JP" => "日本語",
        // Typora's spell list says Русский (its UI-language
        // list says Русский Язык; D-69).
        "ru_RU" => "Русский",
        "sk_SK" => "Slovenčina",
        "sl_SI" => "Slovenščina",
        "sv_SE" => "Svenska",
        "th_TH" => "ภาษาไทย",
        "tr_TR" => "Türkçe",
        "uk_UA" => "Українська мова",
        "vi_VN" => "Tiếng Việt",
        _ => return code.to_string(),
    };
    name.to_string()
}

/// Candidate remote `dir/stem` paths for `language`, best first:
/// the known LibreOffice layout, then the common patterns
/// (`<lang>/<lang>`, `<base>/<lang>`, `<lang>/<base>`). Empty for
/// a stem that is not a plausible language (path safety).
pub fn dictionary_download_candidates(language: &str) -> Vec<String> {
    if !valid_language(language) {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    if let Some((_, remote)) = DOWNLOADABLE_DICTIONARIES
        .iter()
        .find(|(stem, _)| *stem == language)
    {
        push(remote.to_string());
    }
    let base = language.split(['_', '-']).next().unwrap_or(language);
    push(format!("{language}/{language}"));
    push(format!("{base}/{language}"));
    push(format!("{language}/{base}"));
    out
}


/// CLD-style language detection (D-69): script first, then
/// stopword scoring for Latin/Cyrillic languages. Returns a
/// Hunspell stem; CJK text maps to zh_CN (no Hunspell checking
/// needed, the caller keeps en_US for embedded Latin words).
/// Deterministic and offline — no network, no model download.
pub fn detect_language(text: &str) -> &'static str {
    let sample: String = text.chars().take(8000).collect();
    let mut cjk = 0usize; let mut kana = 0usize; let mut hangul = 0usize;
    let mut cyrillic = 0usize; let mut arabic = 0usize; let mut hebrew = 0usize;
    let mut greek = 0usize; let mut thai = 0usize; let mut devanagari = 0usize;
    for c in sample.chars() {
        match c {
            '\u{4e00}'..='\u{9fff}' => cjk += 1,
            '\u{3040}'..='\u{30ff}' => kana += 1,
            '\u{ac00}'..='\u{d7af}' => hangul += 1,
            '\u{0400}'..='\u{04ff}' => cyrillic += 1,
            '\u{0600}'..='\u{06ff}' => arabic += 1,
            '\u{0590}'..='\u{05ff}' => hebrew += 1,
            '\u{0370}'..='\u{03ff}' => greek += 1,
            '\u{0e00}'..='\u{0e7f}' => thai += 1,
            '\u{0900}'..='\u{097f}' => devanagari += 1,
            _ => {}
        }
    }
    let script_max = [cjk, kana, hangul, arabic, hebrew, greek, thai, devanagari]
        .into_iter().max().unwrap_or(0);
    if script_max >= 8 {
        if kana >= script_max { return "ja_JP"; }
        if hangul >= script_max { return "ko_KR"; }
        if arabic >= script_max { return "ar_EG"; }
        if hebrew >= script_max { return "he_IL"; }
        if greek >= script_max { return "el_GR"; }
        if thai >= script_max { return "th_TH"; }
        if devanagari >= script_max { return "hi_IN"; }
        if cjk >= script_max { return "zh_CN"; }
    }
    // Stopword profiles (function words are the strongest signal).
    const PROFILES: &[(&str, &[&str])] = &[
        ("en_US", &["the","and","of","to","in","is","you","that","it","with","for","on","are","this","be","have","not","but","they","from"]),
        ("de_DE", &["der","die","und","ist","den","von","zu","mit","sich","des","auf","für","ist","im","dem","nicht","ein","eine","als","auch"]),
        ("fr_FR", &["le","la","les","de","des","et","est","à","un","une","dans","que","qui","pour","pas","sur","plus","par","au","aux"]),
        ("es_ES", &["el","la","los","las","de","y","en","un","una","es","por","con","para","que","del","se","las","su","al","lo"]),
        ("pt_BR", &["o","a","os","as","de","e","em","um","uma","é","por","com","para","que","do","da","se","não","ao","mais"]),
        ("it_IT", &["il","lo","la","i","gli","le","di","e","in","un","una","che","per","con","del","sono","non","si","più","anche"]),
        ("nl_NL", &["de","het","een","van","ik","te","dat","die","in","een","hij","het","niet","zijn","is","op","aan","met","als","voor"]),
        ("pl_PL", &["i","w","nie","to","się","na","z","do","jest","jak","ale","po","co","tak","za","od","dla","przez","czy","tylko"]),
        ("tr_TR", &["bir","ve","de","da","bu","ne","çok","için","gibi","daha","en","hiç","kadar","sonra","önce","ile","ama","çünkü","hem","ya"]),
        ("id_ID", &["yang","dan","di","ke","dari","ini","itu","dengan","untuk","tidak","ada","akan","pada","juga","saya","atau","dalam","bisa","lebih","sudah"]),
        ("vi_VN", &["và","của","là","trong","có","được","cho","với","không","một","các","người","này","đã","để","từ","khi","như","về","theo"]),
        ("sv_SE", &["och","det","att","i","en","jag","hon","som","han","på","den","med","var","sig","för","så","till","är","men","ett"]),
        ("da_DK", &["og","det","at","i","en","jeg","hun","som","han","på","den","med","var","sig","for","så","til","er","men","et"]),
        ("cs_CZ", &["a","se","na","je","v","to","že","s","z","do","si","i","o","po","pro","jak","ale","k","u","za"]),
        ("ro_RO", &["și","în","de","la","un","o","pe","este","cu","nu","a","din","care","pentru","mai","prin","după","sub","între","până"]),
        ("hu_HU", &["a","az","és","hogy","nem","van","volt","meg","el","is","azt","ezt","de","mint","csak","igen","nagyon","már","még","kell"]),
        ("ru_RU", &["в","и","не","на","я","быть","он","с","что","а","по","это","она","этот","к","но","они","мы","как","из"]),
        ("uk_UA", &["в","і","не","на","я","бути","він","з","що","а","по","це","вона","цей","до","але","вони","ми","як","із"]),
        ("bg_BG", &["в","и","не","на","аз","да","той","с","че","а","по","това","тя","този","към","но","те","ние","как","от"]),
    ];
    let words: Vec<String> = sample.to_lowercase()
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty()).map(|w| w.to_string()).collect();
    if words.is_empty() { return DEFAULT_SPELL_LANGUAGE; }
    let mut best = (DEFAULT_SPELL_LANGUAGE, 0usize);
    for (lang, stops) in PROFILES {
        // Cyrillic profiles only compete on Cyrillic text and vice versa.
        let cyr_profile = matches!(*lang, "ru_RU" | "uk_UA" | "bg_BG");
        if cyr_profile != (cyrillic >= 8) { continue; }
        let score = words.iter().filter(|w| stops.contains(&w.as_str())).count();
        if score > best.1 { best = (lang, score); }
    }
    best.0
}

/// One discovered Hunspell dictionary: `<language>.aff` + `.dic`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredDictionary {
    /// Hunspell stem, e.g. "en_US", "de_DE".
    pub language: String,
    pub aff: PathBuf,
    pub dic: PathBuf,
    /// The vendored en_US, not yet installed on disk (its paths are
    /// where `install_vendored` will put it).
    pub builtin: bool,
}

/// Directories searched for dictionaries, best first: the user
/// folder wins over system folders for the same language.
pub fn dictionary_search_dirs() -> Vec<PathBuf> {
    crate::config::migrate_legacy_config();
    let mut dirs = vec![dict_dir()];
    if let Some(legacy) = legacy_dict_dir() {
        dirs.push(legacy);
    }
    #[cfg(unix)]
    dirs.extend([
        PathBuf::from("/usr/share/hunspell"),
        PathBuf::from("/usr/share/myspell"),
        PathBuf::from("/usr/local/share/hunspell"),
    ]);
    dirs
}

/// A plausible Hunspell language stem ("en_US", "de_DE", "fr",
/// "zh_CN"): starts with a letter, then letters/digits/`_`/`-`.
/// Anything else (spaces, dots, path tricks) is not a dictionary.
fn valid_language(stem: &str) -> bool {
    let mut chars = stem.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    stem.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Discover dictionaries in `dirs` (in priority order): every
/// `<lang>.aff` with a sibling `<lang>.dic`. The first directory
/// providing a language wins; the result is sorted by language.
pub fn discover_in_dirs(dirs: &[PathBuf]) -> Vec<DiscoveredDictionary> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<DiscoveredDictionary> = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for aff in paths {
            if aff.extension().and_then(|e| e.to_str()) != Some("aff") {
                continue;
            }
            let Some(stem) = aff.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if !valid_language(stem) || seen.contains(stem) {
                continue;
            }
            let dic = aff.with_extension("dic");
            if !dic.is_file() {
                continue;
            }
            seen.insert(stem.to_string());
            out.push(DiscoveredDictionary {
                language: stem.to_string(),
                aff,
                dic,
                builtin: false,
            });
        }
    }
    out.sort_by(|a, b| a.language.cmp(&b.language));
    out
}

/// All selectable dictionaries: discovered ones plus the vendored
/// built-in en_US when no en_US exists on disk yet.
pub fn discover_dictionaries() -> Vec<DiscoveredDictionary> {
    let mut found = discover_in_dirs(&dictionary_search_dirs());
    if !found.iter().any(|d| d.language == DEFAULT_SPELL_LANGUAGE) {
        let dir = dict_dir();
        found.push(DiscoveredDictionary {
            language: DEFAULT_SPELL_LANGUAGE.to_string(),
            aff: dir.join("en_US.aff"),
            dic: dir.join("en_US.dic"),
            builtin: true,
        });
        found.sort_by(|a, b| a.language.cmp(&b.language));
    }
    found
}

/// Install the vendored built-in dictionary into the user dict dir
/// (only files that are not already there). Returns the paths.
pub fn install_vendored() -> std::io::Result<(PathBuf, PathBuf)> {
    let dir = dict_dir();
    std::fs::create_dir_all(&dir)?;
    let aff = dir.join("en_US.aff");
    let dic = dir.join("en_US.dic");
    if !aff.exists() {
        std::fs::write(&aff, VENDORED_AFF)?;
    }
    if !dic.exists() {
        std::fs::write(&dic, VENDORED_DIC)?;
    }
    Ok((aff, dic))
}

/// Hard cap on one downloaded dictionary file (en_US.dic is well
/// under 1 MiB; the cap only stops a broken/hostile response).
const MAX_DICT_BYTES: u64 = 16 * 1024 * 1024;

/// GET `url` with ureq (already a dependency for remote images) —
/// no external `curl` process, which Windows/macOS installs cannot
/// be assumed to provide. Returns the body, capped at
/// [`MAX_DICT_BYTES`]; HTTP errors and timeouts are error strings.
fn fetch_dict_file(url: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let response = crate::util::http_agent(url)
        .get(url)
        .timeout(std::time::Duration::from_secs(30))
        .call()
        .map_err(|e| format!("download failed: {}", crate::util::http_error(&e)))?;
    let mut buf = Vec::new();
    response
        .into_reader()
        .take(MAX_DICT_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("download failed: {}", e))?;
    if buf.len() as u64 > MAX_DICT_BYTES {
        return Err("download failed: dictionary file too large".to_string());
    }
    if buf.is_empty() {
        return Err("download failed: empty response".to_string());
    }
    Ok(buf)
}

/// Download `language`'s dictionary (both files) from LibreOffice
/// into the user dict dir via ureq, trying each candidate remote
/// path until one yields a valid pair. The pair is staged and
/// validated before either file is replaced, and the previous
/// pair is kept as backup until both renames succeed — a failed
/// or corrupt download never leaves a mismatched .aff/.dic pair
/// or truncates a working dictionary. Installed files are named
/// `<language>.aff/.dic` regardless of the remote stem. Runs on
/// a background thread (see app).
pub fn download_dictionary_for(language: &str) -> Result<(), String> {
    let candidates = dictionary_download_candidates(language);
    if candidates.is_empty() {
        return Err(format!("no downloadable dictionary for {language}"));
    }
    let mut last_err = String::new();
    for remote in &candidates {
        match download_dictionary_with(&dict_dir(), language, &|name| {
            fetch_dict_file(&format!("{}/{}{}", DICT_BASE_URL, remote, name))
        }) {
            Ok(()) => return Ok(()),
            Err(e) => last_err = e,
        }
    }
    Err(format!(
        "could not download the {language} dictionary: {last_err}"
    ))
}

/// Core of `download_dictionary_for` with injectable fetch, for
/// tests. `fetch` receives the file suffix (".aff" / ".dic").
fn download_dictionary_with(
    dir: &std::path::Path,
    language: &str,
    fetch: &dyn Fn(&str) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    use std::io::Write;
    if !valid_language(language) {
        return Err(format!("invalid dictionary language: {language}"));
    }
    let aff_name = format!("{language}.aff");
    let dic_name = format!("{language}.dic");
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("cannot create dictionary folder: {}", e))?;
    // Fetch BOTH files before touching the installed pair.
    let aff_bytes = fetch(".aff").map_err(|e| format!("{} ({})", e, aff_name))?;
    let dic_bytes = fetch(".dic").map_err(|e| format!("{} ({})", e, dic_name))?;
    // Stage both under unpredictable O_EXCL temp names.
    let stage = |name: &str, bytes: &[u8]| -> Result<std::path::PathBuf, String> {
        for _ in 0..16 {
            let tmp = dir.join(format!(
                ".{}.tmp-{}",
                name,
                crate::util::random_suffix()
            ));
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&tmp) {
                Ok(mut f) => {
                    f.write_all(bytes)
                        .and_then(|_| f.sync_all())
                        .map_err(|e| {
                            let _ = std::fs::remove_file(&tmp);
                            format!("cannot install {}: {}", name, e)
                        })?;
                    return Ok(tmp);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("cannot install {}: {}", name, e)),
            }
        }
        Err(format!("cannot install {}: temp file collision", name))
    };
    let tmp_aff = stage(&aff_name, &aff_bytes)?;
    let tmp_dic = match stage(&dic_name, &dic_bytes) {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_aff);
            return Err(e);
        }
    };
    // Validate the staged pair as a pair before installing.
    if let Err(e) = validate_dictionary(&tmp_aff, &tmp_dic) {
        let _ = std::fs::remove_file(&tmp_aff);
        let _ = std::fs::remove_file(&tmp_dic);
        return Err(format!("downloaded dictionary is invalid: {}", e));
    }
    // Install: move the old pair aside, rename the new pair in,
    // roll back on any failure, drop backups on success.
    let out_aff = dir.join(&aff_name);
    let out_dic = dir.join(&dic_name);
    let backup = |out: &std::path::Path| -> Option<std::path::PathBuf> {
        if out.exists() {
            let bak = dir.join(format!(
                ".{}.bak-{}",
                out.file_name()?.to_string_lossy(),
                crate::util::random_suffix()
            ));
            std::fs::rename(out, &bak).ok().map(|_| bak)
        } else {
            None
        }
    };
    let bak_aff = backup(&out_aff);
    let bak_dic = backup(&out_dic);
    let install = std::fs::rename(&tmp_aff, &out_aff)
        .and_then(|_| std::fs::rename(&tmp_dic, &out_dic));
    match install {
        Ok(()) => {
            for bak in [bak_aff, bak_dic].into_iter().flatten() {
                let _ = std::fs::remove_file(bak);
            }
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_aff);
            let _ = std::fs::remove_file(&tmp_dic);
            let _ = std::fs::remove_file(&out_aff);
            let _ = std::fs::remove_file(&out_dic);
            if let Some(bak) = bak_aff {
                let _ = std::fs::rename(&bak, &out_aff);
            }
            if let Some(bak) = bak_dic {
                let _ = std::fs::rename(&bak, &out_dic);
            }
            Err(format!("cannot install dictionary: {}", e))
        }
    }
}

/// File-safe form of a language stem for per-language word lists.
fn sanitize_language(lang: &str) -> String {
    let s: String = lang
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() {
        DEFAULT_SPELL_LANGUAGE.to_string()
    } else {
        s
    }
}

/// User-dictionary file for `lang` inside `dir`. en_US keeps the
/// historical name so existing user words keep working.
fn user_dict_file_in(dir: &Path, lang: &str) -> PathBuf {
    if lang == DEFAULT_SPELL_LANGUAGE {
        dir.join("user.dic")
    } else {
        dir.join(format!("user.{}.dic", sanitize_language(lang)))
    }
}

/// Ignore-list file for `lang` inside `dir` (same naming rule).
fn ignored_file_in(dir: &Path, lang: &str) -> PathBuf {
    if lang == DEFAULT_SPELL_LANGUAGE {
        dir.join("ignored.txt")
    } else {
        dir.join(format!("ignored.{}.txt", sanitize_language(lang)))
    }
}

/// Load a one-word-per-line word list; missing file = empty set.
pub fn load_word_list(path: &Path) -> HashSet<String> {
    std::fs::read_to_string(path)
        .map(|text| {
            text.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Append `word` to a word-list file (creating folders as needed).
/// Returns false when the word was already present or the write
/// failed; the in-memory set is updated by the caller either way.
pub fn append_word(path: &Path, word: &str) -> bool {
    if load_word_list(path).contains(word) {
        return false;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    use std::io::Write;
    match std::fs::OpenOptions::new().create(true).append(true).open(path) {
        Ok(mut f) => writeln!(f, "{word}").is_ok(),
        Err(_) => false,
    }
}

/// Sanity-check a dictionary pair before handing it to Hunspell
/// (which silently accepts garbage and then flags everything):
/// both files readable and non-empty, and the `.dic` starts with
/// the Hunspell word-count line followed by at least one word.
/// Byte-based, so legacy-encoded dictionaries (ISO8859-1 etc.)
/// still pass.
fn validate_dictionary(aff: &Path, dic: &Path) -> Result<(), String> {
    let aff_len = std::fs::metadata(aff).map(|m| m.len()).unwrap_or(0);
    if aff_len == 0 {
        return Err(format!("dictionary rules file is missing or empty: {}", aff.display()));
    }
    let bytes = std::fs::read(dic)
        .map_err(|e| format!("cannot read dictionary {}: {}", dic.display(), e))?;
    let mut lines = bytes.split(|b| *b == b'\n').filter(|l| !l.trim_ascii().is_empty());
    let first = lines.next().unwrap_or(&[]);
    let count: Option<usize> = std::str::from_utf8(first.trim_ascii())
        .ok()
        .and_then(|s| s.parse().ok());
    match count {
        Some(n) if n > 0 && lines.next().is_some() => Ok(()),
        _ => Err(format!(
            "not a Hunspell dictionary (no word-count header): {}",
            dic.display()
        )),
    }
}


// ---------------------------------------------------------------------
// libhunspell, loaded at runtime (dlopen) — never a link-time dep.
// ---------------------------------------------------------------------

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::{Arc, OnceLock};

type HunspellCreate = unsafe extern "C" fn(*const c_char, *const c_char) -> *mut c_void;
type HunspellDestroy = unsafe extern "C" fn(*mut c_void);
type HunspellSpell = unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int;
type HunspellSuggest =
    unsafe extern "C" fn(*mut c_void, *mut *mut *mut c_char, *const c_char) -> c_int;
type HunspellFreeList = unsafe extern "C" fn(*mut c_void, *mut *mut *mut c_char, c_int);

/// The dlopened libhunspell plus the five entry points we use.
/// The library handle is intentionally never closed (the library
/// lives for the process lifetime, like the mmap'd fonts).
struct HunspellLib {
    create: HunspellCreate,
    destroy: HunspellDestroy,
    spell: HunspellSpell,
    suggest: HunspellSuggest,
    free_list: HunspellFreeList,
}

/// Library file names tried, in order. `OPENMD_HUNSPELL_LIB`, when
/// set, is the only candidate (explicit user/test override).
pub(crate) fn hunspell_library_candidates() -> Vec<String> {
    if let Some(path) = std::env::var_os("OPENMD_HUNSPELL_LIB") {
        return vec![path.to_string_lossy().to_string()];
    }
    #[cfg(target_os = "windows")]
    {
        vec![
            "hunspell.dll".into(),
            "libhunspell.dll".into(),
            "libhunspell-1.7.dll".into(),
        ]
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            "libhunspell-1.7.dylib".into(),
            "libhunspell.dylib".into(),
            "/opt/homebrew/lib/libhunspell-1.7.dylib".into(),
            "/opt/homebrew/lib/libhunspell.dylib".into(),
            "/usr/local/lib/libhunspell-1.7.dylib".into(),
            "/usr/local/lib/libhunspell.dylib".into(),
        ]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        vec![
            "libhunspell-1.7.so.0".into(),
            "libhunspell.so.0".into(),
            "libhunspell-1.6.so.0".into(),
            "libhunspell.so".into(),
        ]
    }
}

#[cfg(unix)]
pub(crate) fn dlopen_library(name: &str) -> Option<*mut c_void> {
    extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    }
    const RTLD_NOW: c_int = 2;
    let cname = CString::new(name).ok()?;
    let handle = unsafe { dlopen(cname.as_ptr(), RTLD_NOW) };
    if handle.is_null() { None } else { Some(handle) }
}

#[cfg(unix)]
pub(crate) fn dlsym_library(handle: *mut c_void, symbol: &str) -> Option<*mut c_void> {
    extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    let csym = CString::new(symbol).ok()?;
    let ptr = unsafe { dlsym(handle, csym.as_ptr()) };
    if ptr.is_null() { None } else { Some(ptr) }
}

#[cfg(windows)]
pub(crate) fn dlopen_library(name: &str) -> Option<*mut c_void> {
    extern "system" {
        fn LoadLibraryA(filename: *const c_char) -> *mut c_void;
    }
    let cname = CString::new(name).ok()?;
    let handle = unsafe { LoadLibraryA(cname.as_ptr()) };
    if handle.is_null() { None } else { Some(handle) }
}

#[cfg(windows)]
pub(crate) fn dlsym_library(handle: *mut c_void, symbol: &str) -> Option<*mut c_void> {
    extern "system" {
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    let csym = CString::new(symbol).ok()?;
    let ptr = unsafe { GetProcAddress(handle, csym.as_ptr()) };
    if ptr.is_null() { None } else { Some(ptr) }
}

/// Try to load libhunspell from `candidates`. The error string is
/// user-facing: it lands in `SpellChecker::error` and Settings.
fn load_hunspell_from(candidates: &[String]) -> Result<Arc<HunspellLib>, String> {
    for name in candidates {
        let Some(handle) = dlopen_library(name) else {
            continue;
        };
        // SAFETY: the symbols are the documented Hunspell C API;
        // each pointer is checked non-null before transmuting to
        // the matching function type.
        unsafe {
            let (Some(create), Some(destroy), Some(spell), Some(suggest), Some(free_list)) = (
                dlsym_library(handle, "Hunspell_create"),
                dlsym_library(handle, "Hunspell_destroy"),
                dlsym_library(handle, "Hunspell_spell"),
                dlsym_library(handle, "Hunspell_suggest"),
                dlsym_library(handle, "Hunspell_free_list"),
            ) else {
                continue;
            };
            return Ok(Arc::new(HunspellLib {
                create: std::mem::transmute::<*mut c_void, HunspellCreate>(create),
                destroy: std::mem::transmute::<*mut c_void, HunspellDestroy>(destroy),
                spell: std::mem::transmute::<*mut c_void, HunspellSpell>(spell),
                suggest: std::mem::transmute::<*mut c_void, HunspellSuggest>(suggest),
                free_list: std::mem::transmute::<*mut c_void, HunspellFreeList>(free_list),
            }));
        }
    }
    Err(format!(
        "libhunspell not found (tried {}); spellcheck is disabled — install libhunspell (e.g. the libhunspell-1.7-0 / hunspell package) to enable it",
        candidates.join(", ")
    ))
}

/// The process-wide libhunspell, loaded lazily on first use (so
/// headless export and spellcheck-off sessions never touch it).
fn hunspell_library() -> Result<Arc<HunspellLib>, String> {
    static LIB: OnceLock<Result<Arc<HunspellLib>, String>> = OnceLock::new();
    LIB.get_or_init(|| load_hunspell_from(&hunspell_library_candidates()))
        .clone()
}

/// One Hunspell handle bound to its library.
struct Engine {
    lib: Arc<HunspellLib>,
    handle: *mut c_void,
}

// SAFETY: `Send` only transfers ownership of the handle to another
// thread; it does not share it. `Engine` stays `!Sync` (the raw
// pointer), so `&Engine` can never cross threads and the handle is
// only ever used from the thread that owns it — which is what
// moving a freshly built `OpenMdApp` from the startup-prep thread
// to the UI thread needs (at that point the checker is still lazy
// and `inner` is `None` anyway). Hunspell handles have no thread
// affinity; concurrent use of one handle would be unsound, and
// nothing here permits it.
unsafe impl Send for Engine {}

impl Engine {
    fn new(lib: Arc<HunspellLib>, aff: &Path, dic: &Path) -> Option<Self> {
        let aff = CString::new(aff.to_string_lossy().as_bytes()).ok()?;
        let dic = CString::new(dic.to_string_lossy().as_bytes()).ok()?;
        // SAFETY: paths are NUL-terminated C strings for the call.
        let handle = unsafe { (lib.create)(aff.as_ptr(), dic.as_ptr()) };
        if handle.is_null() {
            None
        } else {
            Some(Self { lib, handle })
        }
    }

    fn check(&self, word: &str) -> bool {
        let Ok(word) = CString::new(word) else {
            return true;
        };
        // SAFETY: handle is live (owned by self), word is a C string.
        unsafe { (self.lib.spell)(self.handle, word.as_ptr()) != 0 }
    }

    fn suggest(&self, word: &str) -> Vec<String> {
        let Ok(word) = CString::new(word) else {
            return Vec::new();
        };
        let mut list: *mut *mut c_char = std::ptr::null_mut();
        // SAFETY: Hunspell allocates `list` (count strings) and
        // Hunspell_free_list releases it; strings are copied out
        // before freeing.
        unsafe {
            let n = (self.lib.suggest)(self.handle, &mut list, word.as_ptr());
            let mut out = Vec::new();
            if n > 0 && !list.is_null() {
                for i in 0..n as isize {
                    let item = *list.offset(i);
                    if !item.is_null() {
                        out.push(CStr::from_ptr(item).to_string_lossy().to_string());
                    }
                }
                (self.lib.free_list)(self.handle, &mut list, n);
            }
            out
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: handle came from Hunspell_create and is destroyed
        // exactly once, here.
        unsafe { (self.lib.destroy)(self.handle) }
    }
}

/// The spell engine: a Hunspell handle plus a per-word cache, the
/// persisted user dictionary and the persisted ignore set, all for
/// one selected `language`.
pub struct SpellChecker {
    inner: Option<Engine>,
    /// Selected dictionary language ("en_US", "de_DE", …).
    pub language: String,
    /// Dictionary in use, for the settings panel
    /// ("en_US" / "en_US (built-in)" / "de_DE").
    pub dict_name: String,
    /// Why no dictionary is loaded, when `available()` is false
    /// (missing or corrupt dictionary). Shown in settings.
    #[allow(dead_code)] // read by tests; UI shows the missing-dict label
    pub error: Option<String>,
    word_cache: HashMap<String, bool>,
    ignored: HashSet<String>,
    user_words: HashSet<String>,
    /// Where user words / ignores persist (per language; injectable
    /// for tests).
    user_dict_file: PathBuf,
    ignored_file: PathBuf,
    /// Lazy construction (v13): `true` until the first real use.
    /// Building the checker discovers dictionaries, dlopens
    /// libhunspell, loads the Hunspell engine and reads the user
    /// word lists — all of which used to run synchronously in
    /// every window constructor, spellcheck on or off, before the
    /// first frame. A lazy checker does none of it until
    /// `ensure_init` (first check/suggest/settings visit, or the
    /// frame after startup when spellcheck is enabled).
    pending: bool,
}

impl SpellChecker {
    /// Checker for the default language (vendored en_US).
    #[cfg(test)]
    pub fn new() -> Self {
        Self::with_language(DEFAULT_SPELL_LANGUAGE)
    }

    /// Test checker whose user-word files live in `user_dir`
    /// (no dictionary discovered, so nothing touches the real
    /// config folder; user words/ignores still persist).
    #[cfg(test)]
    pub fn with_user_dir(language: &str, user_dir: &Path) -> Self {
        Self::from_discovered(language, &[], user_dir)
    }

    /// Checker for `language`, discovered from the standard search
    /// directories. Missing/corrupt dictionaries yield an
    /// unavailable checker with `error` set — never a panic, and
    /// `check_word` then flags nothing.
    pub fn with_language(language: &str) -> Self {
        let language = if language.trim().is_empty() || language.trim() == "auto" {
            DEFAULT_SPELL_LANGUAGE
        } else {
            language.trim()
        };
        Self::from_discovered(language, &discover_dictionaries(), &dict_dir())
    }

    /// Build from an explicit discovery result and user-word folder
    /// (the testable core of `with_language`).
    fn from_discovered(
        language: &str,
        discovered: &[DiscoveredDictionary],
        user_dir: &Path,
    ) -> Self {
        Self::from_discovered_with_lib(language, discovered, user_dir, &hunspell_library())
    }

    /// `from_discovered` with an injectable library load result,
    /// so the missing-libhunspell degradation is unit-testable.
    fn from_discovered_with_lib(
        language: &str,
        discovered: &[DiscoveredDictionary],
        user_dir: &Path,
        lib: &Result<Arc<HunspellLib>, String>,
    ) -> Self {
        let user_dict_file = user_dict_file_in(user_dir, language);
        let ignored_file = ignored_file_in(user_dir, language);
        let unavailable = |error: String| Self {
            inner: None,
            language: language.to_string(),
            dict_name: language.to_string(),
            error: Some(error),
            word_cache: HashMap::new(),
            ignored: load_word_list(&ignored_file),
            user_words: load_word_list(&user_dict_file),
            user_dict_file: user_dict_file.clone(),
            ignored_file: ignored_file.clone(),
            pending: false,
        };
        // No libhunspell on this machine: spellcheck pauses with
        // a clear reason; the app itself runs normally.
        let lib = match lib {
            Ok(lib) => lib.clone(),
            Err(e) => return unavailable(e.clone()),
        };
        let Some(entry) = discovered.iter().find(|d| d.language == language) else {
            return unavailable(format!("no Hunspell dictionary found for {language}"));
        };
        let (aff, dic) = if entry.builtin {
            match install_vendored() {
                Ok(paths) => paths,
                Err(e) => {
                    return unavailable(format!(
                        "cannot install the built-in en_US dictionary: {e}"
                    ))
                }
            }
        } else {
            (entry.aff.clone(), entry.dic.clone())
        };
        if let Err(e) = validate_dictionary(&aff, &dic) {
            return unavailable(e);
        }
        let name = if entry.builtin {
            format!("{language} (built-in)")
        } else {
            language.to_string()
        };
        Self::from_paths(lib, &aff, &dic, &name, language, user_dict_file, ignored_file)
    }

    fn from_paths(
        lib: Arc<HunspellLib>,
        aff: &Path,
        dic: &Path,
        name: &str,
        language: &str,
        user_dict_file: PathBuf,
        ignored_file: PathBuf,
    ) -> Self {
        let engine = Engine::new(lib, aff, dic);
        let error = if engine.is_none() {
            Some(format!(
                "Hunspell could not load the {} dictionary",
                language
            ))
        } else {
            None
        };
        Self {
            inner: engine,
            language: language.to_string(),
            dict_name: name.to_string(),
            error,
            word_cache: HashMap::new(),
            ignored: load_word_list(&ignored_file),
            user_words: load_word_list(&user_dict_file),
            user_dict_file,
            ignored_file,
            pending: false,
        }
    }

    /// A checker that has not touched the disk or libhunspell yet
    /// (see `pending`). Window construction uses this so cold
    /// start never pays for spellcheck; the app initialises it
    /// after the first frame when the setting is on, and any real
    /// use initialises it on demand.
    pub fn lazy(language: &str) -> Self {
        let language = if language.trim().is_empty() || language.trim() == "auto" {
            DEFAULT_SPELL_LANGUAGE
        } else {
            language.trim()
        };
        let dir = dict_dir();
        Self {
            inner: None,
            language: language.to_string(),
            dict_name: language.to_string(),
            error: None,
            word_cache: HashMap::new(),
            ignored: HashSet::new(),
            user_words: HashSet::new(),
            user_dict_file: user_dict_file_in(&dir, language),
            ignored_file: ignored_file_in(&dir, language),
            pending: true,
        }
    }

    /// Has this checker deferred its construction (see `lazy`)?
    pub fn is_pending(&self) -> bool {
        self.pending
    }

    /// Run the deferred construction, once.
    pub fn ensure_init(&mut self) {
        if self.pending {
            let language = self.language.clone();
            *self = Self::with_language(&language);
        }
    }

    /// Switch the dictionary language (settings picker). User words
    /// and ignores reload from that language's own files.
    pub fn set_language(&mut self, language: &str) {
        *self = Self::with_language(language);
    }

    /// Rebuild the engine for the current language (after a
    /// dictionary download). The user dictionary and ignore set
    /// reload from their files.
    pub fn reload(&mut self) {
        let language = self.language.clone();
        *self = Self::with_language(&language);
    }

    /// Is a dictionary loaded? False while lazy construction is
    /// still pending — callers that need the real answer (settings,
    /// status after startup) call `ensure_init` first.
    pub fn available(&self) -> bool {
        self.inner.is_some()
    }

    /// Is `word` spelled correctly? Words with no letters, words
    /// containing digits, all-caps acronyms and single letters are
    /// treated as correct. Results are cached per word.
    pub fn check_word(&mut self, word: &str) -> bool {
        self.ensure_init();
        if word.is_empty()
            || !word.chars().any(|c| c.is_alphabetic())
            || word.chars().any(|c| c.is_numeric())
            || word.chars().all(|c| !c.is_lowercase())
            || word.len() == 1
        {
            return true;
        }
        if let Some(&ok) = self.word_cache.get(word) {
            return ok;
        }
        if self.ignored.contains(word) || self.user_words.contains(word) {
            return true;
        }
        let ok = match &self.inner {
            Some(engine) if !word.contains('\0') => engine.check(word),
            _ => true,
        };
        // Bound the cache: a document rarely needs more than a few
        // thousand distinct words; drop it rather than grow forever.
        if self.word_cache.len() > 5000 {
            self.word_cache.clear();
        }
        self.word_cache.insert(word.to_string(), ok);
        ok
    }

    /// Suggestions for a misspelled word (up to `limit`).
    pub fn suggest(&mut self, word: &str, limit: usize) -> Vec<String> {
        self.ensure_init();
        match &self.inner {
            Some(engine) if !word.contains('\0') => {
                engine.suggest(word).into_iter().take(limit).collect()
            }
            _ => Vec::new(),
        }
    }

    /// Ignore `word`, persisted to this language's ignore file so
    /// it stays ignored across sessions.
    pub fn ignore(&mut self, word: &str) {
        self.ensure_init();
        if self.ignored.insert(word.to_string()) {
            append_word(&self.ignored_file, word);
        }
        self.word_cache.insert(word.to_string(), true);
    }

    /// Add `word` to this language's user dictionary, persisted
    /// across sessions.
    pub fn add_to_dictionary(&mut self, word: &str) {
        self.ensure_init();
        if self.user_words.insert(word.to_string()) {
            append_word(&self.user_dict_file, word);
        }
        self.word_cache.insert(word.to_string(), true);
    }

    /// Is `word` in the user dictionary? (Used by tests; the UI
    /// only offers Add for words that are still flagged.)
    #[allow(dead_code)]
    pub fn in_user_dictionary(&mut self, word: &str) -> bool {
        self.ensure_init();
        self.user_words.contains(word)
    }
}

/// Split text into word tokens: (byte_start, byte_end, word). A word is
/// a run of letters with optional internal apostrophes ("don't",
/// "O'Brien"); digits, punctuation and whitespace break words.
pub fn word_tokens(text: &str) -> Vec<(usize, usize, &str)> {
    let mut out = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let (start, ch) = chars[i];
        if !ch.is_alphabetic() {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < chars.len() {
            let (_pos, c) = chars[j];
            if c.is_alphabetic() {
                j += 1;
            } else if c == '\''
                && j + 1 < chars.len()
                && chars[j + 1].1.is_alphabetic()
                && j > i
            {
                j += 1;
            } else {
                break;
            }
        }
        let end = if j < chars.len() {
            chars[j].0
        } else {
            text.len()
        };
        out.push((start, end, &text[start..end]));
        i = j;
    }
    out
}

/// Misspelled words in `text`: (byte_start, byte_end, word).
pub fn misspellings(checker: &mut SpellChecker, text: &str) -> Vec<(usize, usize, String)> {
    word_tokens(text)
        .into_iter()
        .filter(|(_, _, w)| !checker.check_word(w))
        .map(|(s, e, w)| (s, e, w.to_string()))
        .collect()
}

/// Count misspelled words in the checkable (prose) spans of a document:
/// paragraphs, headings, quotes, list items and table cells — never
/// code spans, math, images or code blocks.
#[allow(dead_code)] // whole-document count; UI counts chunked per block
pub fn count_misspellings_in(blocks: &[Block], checker: &mut SpellChecker) -> usize {
    let mut n = 0;
    for block in blocks {
        n += count_in_block(block, checker);
    }
    n
}

/// Misspellings in one top-level block (for chunked counting).
pub fn count_in_block(block: &Block, checker: &mut SpellChecker) -> usize {
    use openmd_markdown::BlockKind;
    let mut n = 0;
    match &block.kind {
        BlockKind::Paragraph
        | BlockKind::Heading(_)
        | BlockKind::BlockQuote
        | BlockKind::FootnoteDef { .. } => {
            for span in &block.spans {
                if span.code || span.math || span.image.is_some() {
                    continue;
                }
                n += misspellings(checker, &span.text).len();
            }
            for child in &block.children {
                n += count_in_block(child, checker);
            }
        }
        BlockKind::List { .. } | BlockKind::DefinitionList => {
            for item in &block.items {
                for span in &item.spans {
                    if span.code || span.math || span.image.is_some() {
                        continue;
                    }
                    n += misspellings(checker, &span.text).len();
                }
                for child in &item.children {
                    n += count_in_block(child, checker);
                }
            }
        }
        BlockKind::Table => {
            for row in &block.rows {
                for cell in row {
                    for span in cell {
                        if span.code || span.math || span.image.is_some() {
                            continue;
                        }
                        n += misspellings(checker, &span.text).len();
                    }
                }
            }
        }
        BlockKind::Callout { .. } => {
            for child in &block.children {
                n += count_in_block(child, checker);
            }
        }
        _ => {}
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_language_cld_style() {
        assert_eq!(detect_language("The quick brown fox and the dog are in the house with you"), "en_US");
        assert_eq!(detect_language("Der Hund und die Katze sind in dem Haus und nicht auf der Straße"), "de_DE");
        assert_eq!(detect_language("Le chat et le chien sont dans la maison pour les enfants"), "fr_FR");
        assert_eq!(detect_language("这是中文文本用于语言检测功能测试的内容"), "zh_CN");
        assert_eq!(detect_language("これは日本語のテキストです言語検出のテスト"), "ja_JP");
        assert_eq!(detect_language(""), "en_US");
    }

    #[test]
    fn vendored_dictionary_checks_words() {
        let mut checker = SpellChecker::new();
        assert!(checker.available(), "no dictionary found (vendored or system)");
        assert!(checker.check_word("programming"));
        assert!(checker.check_word("hello"));
        assert!(!checker.check_word("progrmaing"));
        assert!(!checker.check_word("speling"));
        // Acronyms, numbers and single letters are never flagged.
        assert!(checker.check_word("NASA"));
        assert!(checker.check_word("abc123"));
        assert!(checker.check_word("a"));
        // Suggestions include the right word.
        let sug = checker.suggest("progrmaing", 5);
        assert!(!sug.is_empty(), "no suggestions for progrmaing");
        assert!(
            sug.iter().any(|s| s == "programming"),
            "suggestions: {:?}",
            sug
        );
    }

    #[test]
    fn lazy_checker_defers_until_first_use() {
        let mut checker = SpellChecker::lazy("en_US");
        assert!(checker.is_pending());
        assert!(!checker.available(), "pending checker has no engine yet");
        assert_eq!(checker.language, "en_US");
        // First real use runs the full construction.
        assert!(!checker.check_word("progrmaing"));
        assert!(!checker.is_pending());
        assert!(checker.available());
        // ensure_init is idempotent.
        checker.ensure_init();
        assert!(checker.check_word("programming"));
        // Empty language falls back to the default, still lazy.
        let checker = SpellChecker::lazy("  ");
        assert!(checker.is_pending());
        assert_eq!(checker.language, DEFAULT_SPELL_LANGUAGE);
    }

    #[test]
    fn fetch_dict_file_via_ureq_no_curl() {
        use std::io::{Read, Write};
        // One-shot local HTTP server: proves the download path is
        // ureq (no external curl) and HTTP errors are reported.
        let serve = |status: &'static str, body: &'static [u8]| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            std::thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut req = [0u8; 1024];
                    let _ = stream.read(&mut req);
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        status,
                        body.len()
                    );
                    let _ = stream.write_all(body);
                }
            });
            format!("http://{}/en_US.dic", addr)
        };
        let ok = fetch_dict_file(&serve("200 OK", b"word\n")).unwrap();
        assert_eq!(ok, b"word\n");
        let err = fetch_dict_file(&serve("404 Not Found", b"nope")).unwrap_err();
        assert!(err.contains("download failed"), "{err}");
        // Empty body is an error, never an installed empty dictionary.
        assert!(fetch_dict_file(&serve("200 OK", b"")).is_err());
    }

    #[test]
    fn word_tokens_split_text() {
        let toks = word_tokens("Hello, don't stop! O'Brien 123 abc.");
        let words: Vec<&str> = toks.iter().map(|(_, _, w)| *w).collect();
        assert_eq!(words, vec!["Hello", "don't", "stop", "O'Brien", "abc"]);
        // Byte ranges line up with the source text.
        let text = "Hello, don't stop!";
        for (s, e, w) in word_tokens(text) {
            assert_eq!(&text[s..e], w);
        }
    }

    #[test]
    fn misspellings_finds_every_error_in_sentence() {
        // F-39: only the first misspelling got a wavy
        // underline; the checker itself must report all four.
        let mut checker = SpellChecker::new();
        let found = misspellings(
            &mut checker,
            "Thiss is a tset of speling erors here.",
        );
        let words: Vec<&str> = found.iter().map(|(_, _, w)| w.as_str()).collect();
        assert_eq!(words, vec!["Thiss", "tset", "speling", "erors"]);
    }

    #[test]
    fn count_misspellings_skips_code() {
        let mut checker = SpellChecker::new();
        let doc = openmd_markdown::parse(
            "This has a speling error.\n\n`progrmaing` in code is fine.\n",
            &openmd_markdown::Extensions::default(),
        );
        let n = count_misspellings_in(&doc.blocks, &mut checker);
        assert_eq!(n, 1, "only the prose error should count");
    }

    #[test]
    fn ignore_and_user_dictionary_persist() {
        let dir = std::env::temp_dir().join(format!(
            "openmd-spell-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut checker = SpellChecker::new();
        checker.user_dict_file = dir.join("user.dic");
        checker.ignored_file = dir.join("ignored.txt");
        assert!(!checker.check_word("progrmaing"));
        checker.ignore("progrmaing");
        assert!(checker.check_word("progrmaing"));
        assert!(!checker.check_word("OpenMD"));
        checker.add_to_dictionary("OpenMD");
        assert!(checker.check_word("OpenMD"));
        // A fresh checker reading the same files sees both words.
        let mut fresh = SpellChecker::new();
        fresh.ignored = load_word_list(&dir.join("ignored.txt"));
        fresh.user_words = load_word_list(&dir.join("user.dic"));
        assert!(fresh.check_word("progrmaing"));
        assert!(fresh.check_word("OpenMD"));
        assert!(fresh.in_user_dictionary("OpenMD"));
        // Appending twice does not duplicate lines.
        append_word(&dir.join("user.dic"), "OpenMD");
        let text = std::fs::read_to_string(dir.join("user.dic")).unwrap();
        assert_eq!(text.matches("OpenMD").count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discover_switch_and_per_language_word_lists() {
        // Fake a second language: the vendored en_US pair renamed
        // de_DE in a temp folder (this machine has no system
        // hunspell dictionaries to discover for real).
        let dir = std::env::temp_dir().join(format!(
            "openmd-spell-discover-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for lang in ["en_US", "de_DE"] {
            std::fs::write(dir.join(format!("{lang}.aff")), VENDORED_AFF).unwrap();
            std::fs::write(dir.join(format!("{lang}.dic")), VENDORED_DIC).unwrap();
        }
        // Orphan .aff (no .dic) and a non-language stem are ignored.
        std::fs::write(dir.join("fr_FR.aff"), VENDORED_AFF).unwrap();
        std::fs::write(dir.join("not a lang.aff"), VENDORED_AFF).unwrap();
        std::fs::write(dir.join("not a lang.dic"), VENDORED_DIC).unwrap();

        let found = discover_in_dirs(std::slice::from_ref(&dir));
        let langs: Vec<&str> = found.iter().map(|d| d.language.as_str()).collect();
        assert_eq!(langs, vec!["de_DE", "en_US"]);

        // Switch to de_DE: checking works against that dictionary.
        let mut de = SpellChecker::from_discovered("de_DE", &found, &dir);
        assert!(de.available(), "de_DE error: {:?}", de.error);
        assert_eq!(de.language, "de_DE");
        assert_eq!(de.dict_name, "de_DE");
        assert!(de.check_word("hello"));
        assert!(!de.check_word("progrmaing"));
        // Ignore / add-to-dictionary land in de_DE's own files.
        de.ignore("progrmaing");
        de.add_to_dictionary("OpenMD");
        assert!(de.check_word("progrmaing"));
        assert!(dir.join("ignored.de_DE.txt").is_file());
        assert!(dir.join("user.de_DE.dic").is_file());
        assert!(!dir.join("ignored.txt").exists());
        assert!(!dir.join("user.dic").exists());

        // The en_US checker in the same folder does not inherit
        // de_DE's ignores/user words (no cross-language mixing),
        // and a fresh de_DE checker reloads them.
        let mut en = SpellChecker::from_discovered("en_US", &found, &dir);
        assert!(en.available());
        assert!(!en.check_word("progrmaing"));
        assert!(!en.check_word("OpenMD"));
        let mut de2 = SpellChecker::from_discovered("de_DE", &found, &dir);
        assert!(de2.check_word("progrmaing"));
        assert!(de2.in_user_dictionary("OpenMD"));

        // A language with no dictionary: unavailable, error set,
        // nothing flagged, no panic.
        let mut es = SpellChecker::from_discovered("es_ES", &found, &dir);
        assert!(!es.available());
        assert!(es.error.is_some());
        assert_eq!(es.language, "es_ES");
        assert!(es.check_word("progrmaing"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_dictionary_is_reported_not_flagged() {
        let dir = std::env::temp_dir().join(format!(
            "openmd-spell-corrupt-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("de_DE.aff"), "SET UTF-8\n").unwrap();
        std::fs::write(dir.join("de_DE.dic"), "this is not a hunspell dic\nhello\n").unwrap();
        let found = discover_in_dirs(std::slice::from_ref(&dir));
        assert_eq!(found.len(), 1);
        let mut checker = SpellChecker::from_discovered("de_DE", &found, &dir);
        assert!(!checker.available());
        assert!(checker.error.is_some(), "corrupt dic must report an error");
        assert!(checker.check_word("anything"), "paused checker flags nothing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn language_display_names_are_names_not_codes() {
        // D-69: Typora lists "English (US)", "Čeština", …
        assert_eq!(language_display_name("en_US"), "English (US)");
        assert_eq!(language_display_name("en_GB"), "English (UK)");
        assert_eq!(language_display_name("cs_CZ"), "Čeština");
        assert_eq!(language_display_name("pt_BR"), "Português (Brasil)");
        // Every downloadable stem has a real name.
        for code in downloadable_languages() {
            assert_ne!(language_display_name(code), code, "{code} named");
        }
        // D-69 (R8): Typora's spell list order and names,
        // incl. its non-alphabetical tail.
        assert_eq!(TYPORA_SPELL_LANGUAGES.len(), 32);
        assert_eq!(
            &TYPORA_SPELL_LANGUAGES[..4],
            ["en_US", "en_GB", "cs_CZ", "da_DK"]
        );
        assert_eq!(
            &TYPORA_SPELL_LANGUAGES[11..16],
            ["ro_RO", "nl_NL", "hu_HU", "ms_MY", "pl_PL"]
        );
        assert_eq!(
            &TYPORA_SPELL_LANGUAGES[26..],
            ["fa_IR", "ar_EG", "ko_KR", "zh_CN", "ja_JP", "he_IL"]
        );
        for code in TYPORA_SPELL_LANGUAGES {
            assert_ne!(language_display_name(code), *code, "{code} named");
        }
        assert_eq!(language_display_name("ru_RU"), "Русский");
        assert_eq!(language_display_name("ms_MY"), "Orang Melayu");
        assert_eq!(language_display_name("zh_CN"), "中文");
        // Unknown user dictionaries stay identifiable.
        assert_eq!(language_display_name("xx_YY"), "xx_YY");
    }

    #[test]
    fn per_language_word_list_names() {
        let dir = Path::new("/tmp/openmd-dicts");
        assert_eq!(user_dict_file_in(dir, "en_US"), dir.join("user.dic"));
        assert_eq!(ignored_file_in(dir, "en_US"), dir.join("ignored.txt"));
        assert_eq!(user_dict_file_in(dir, "de_DE"), dir.join("user.de_DE.dic"));
        assert_eq!(ignored_file_in(dir, "de_DE"), dir.join("ignored.de_DE.txt"));
    }

    #[test]
    fn missing_libhunspell_degrades_to_unavailable() {
        // Loading from a nonexistent path fails with a clear,
        // user-facing reason (this is the dlopen probe).
        let missing = load_hunspell_from(&["/nonexistent/libhunspell.so.0".to_string()]);
        let err = match &missing { Ok(_) => panic!("missing library must fail to load"), Err(e) => e };
        assert!(err.contains("libhunspell not found"), "error: {err}");
        assert!(err.contains("spellcheck is disabled"), "error: {err}");

        // A checker built without the library: unavailable, error
        // set, flags nothing, suggests nothing — never a panic.
        let dir = std::env::temp_dir().join(format!(
            "openmd-spell-nolib-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("en_US.aff"), VENDORED_AFF).unwrap();
        std::fs::write(dir.join("en_US.dic"), VENDORED_DIC).unwrap();
        let found = discover_in_dirs(std::slice::from_ref(&dir));
        let mut checker =
            SpellChecker::from_discovered_with_lib("en_US", &found, &dir, &missing);
        assert!(!checker.available());
        assert!(
            checker
                .error
                .as_deref()
                .is_some_and(|e| e.contains("libhunspell")),
            "error: {:?}",
            checker.error
        );
        assert!(checker.check_word("progrmaing"), "paused checker flags nothing");
        assert!(checker.suggest("progrmaing", 5).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hunspell_library_candidates_cover_platform_sonames() {
        // With no override env var in the test environment, the
        // candidate list names the platform's usual sonames.
        if std::env::var_os("OPENMD_HUNSPELL_LIB").is_none() {
            let candidates = hunspell_library_candidates();
            assert!(!candidates.is_empty());
            assert!(
                candidates.iter().all(|c| c.contains("hunspell")),
                "candidates: {candidates:?}"
            );
        }
    }

    #[test]
    fn download_candidates_cover_libreoffice_layouts() {
        assert_eq!(
            dictionary_download_candidates("de_DE")[0],
            "de/de_DE_frami"
        );
        assert_eq!(dictionary_download_candidates("fr_FR")[0], "fr_FR/fr");
        assert_eq!(dictionary_download_candidates("en_US")[0], "en/en_US");
        // Unknown but plausible stem: generic patterns attempted.
        let c = dictionary_download_candidates("xx_YY");
        assert!(c.contains(&"xx_YY/xx_YY".to_string()));
        assert!(c.contains(&"xx/xx_YY".to_string()));
        // Path tricks never become a download URL.
        assert!(dictionary_download_candidates("../etc").is_empty());
        assert!(dictionary_download_candidates("a/b").is_empty());
        assert!(downloadable_languages().contains(&"de_DE"));
    }

    #[test]
    fn download_dictionary_for_other_language_names_files_by_stem() {
        let dir = std::env::temp_dir().join(format!(
            "openmd-dict-de-{}-{}",
            std::process::id(),
            crate::util::random_suffix()
        ));
        let fetch = |name: &str| -> Result<Vec<u8>, String> {
            if name == ".aff" {
                Ok(b"SET UTF-8".to_vec())
            } else {
                Ok(b"2\nHallo\nWelt\n".to_vec())
            }
        };
        download_dictionary_with(&dir, "de_DE", &fetch).unwrap();
        assert!(dir.join("de_DE.aff").is_file());
        assert!(dir.join("de_DE.dic").is_file());
        assert!(!dir.join("en_US.aff").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_dictionary_pair_atomic_on_failure() {
        let dir = std::env::temp_dir().join(format!(
            "openmd-dict-pair-{}-{}",
            std::process::id(),
            crate::util::random_suffix()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("en_US.aff"), "old aff").unwrap();
        std::fs::write(dir.join("en_US.dic"), "2\nold\nwords\n").unwrap();
        // Second fetch fails: installed pair untouched.
        let fetch = |name: &str| -> Result<Vec<u8>, String> {
            if name.ends_with(".aff") {
                Ok(b"new aff".to_vec())
            } else {
                Err("network down".to_string())
            }
        };
        assert!(download_dictionary_with(&dir, "en_US", &fetch).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join("en_US.aff")).unwrap(),
            "old aff"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("en_US.dic")).unwrap(),
            "2\nold\nwords\n"
        );
        // Invalid pair (dic without word-count header): untouched.
        let fetch = |name: &str| -> Result<Vec<u8>, String> {
            if name.ends_with(".aff") {
                Ok(b"new aff".to_vec())
            } else {
                Ok(b"not a dictionary".to_vec())
            }
        };
        assert!(download_dictionary_with(&dir, "en_US", &fetch).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join("en_US.aff")).unwrap(),
            "old aff"
        );
        // Valid pair: both replaced together, no temp/backup residue.
        let fetch = |name: &str| -> Result<Vec<u8>, String> {
            if name.ends_with(".aff") {
                Ok(b"new aff".to_vec())
            } else {
                Ok(b"2\nnew\nwords\n".to_vec())
            }
        };
        download_dictionary_with(&dir, "en_US", &fetch).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("en_US.aff")).unwrap(),
            "new aff"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("en_US.dic")).unwrap(),
            "2\nnew\nwords\n"
        );
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names.len(), 2, "residue: {names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
