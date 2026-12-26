//! Multi-language support with built-in English/Portuguese catalogs and
//! downloadable GitHub Releases language packs.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use serde::{Deserialize, Serialize};

const EN_JSON: &str = include_str!("../locales/en.json");
const PT_JSON: &str = include_str!("../locales/pt.json");

/// Upper bound for a downloaded language pack JSON file (2 MiB).
pub const MAX_PACK_SIZE: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    En,
    Pt,
    Fr,
    It,
    Ar,
    Ja,
    Zh,
    De,
    Ru,
    Ko,
    Hi,
    Id,
    Tr,
    Pl,
    Vi,
    Th,
    Nl,
}

impl Language {
    pub const BUILTIN: [Language; 2] = [Language::En, Language::Pt];
    pub const DOWNLOADABLE: [Language; 15] = [
        Language::Fr,
        Language::It,
        Language::Ar,
        Language::Ja,
        Language::Zh,
        Language::De,
        Language::Ru,
        Language::Ko,
        Language::Hi,
        Language::Id,
        Language::Tr,
        Language::Pl,
        Language::Vi,
        Language::Th,
        Language::Nl,
    ];
    pub const ALL: [Language; 17] = [
        Language::En,
        Language::Pt,
        Language::Fr,
        Language::It,
        Language::Ar,
        Language::Ja,
        Language::Zh,
        Language::De,
        Language::Ru,
        Language::Ko,
        Language::Hi,
        Language::Id,
        Language::Tr,
        Language::Pl,
        Language::Vi,
        Language::Th,
        Language::Nl,
    ];

    pub const fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Pt => "pt",
            Self::Fr => "fr",
            Self::It => "it",
            Self::Ar => "ar",
            Self::Ja => "ja",
            Self::Zh => "zh",
            Self::De => "de",
            Self::Ru => "ru",
            Self::Ko => "ko",
            Self::Hi => "hi",
            Self::Id => "id",
            Self::Tr => "tr",
            Self::Pl => "pl",
            Self::Vi => "vi",
            Self::Th => "th",
            Self::Nl => "nl",
        }
    }

    pub const fn native_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Pt => "Português",
            Self::Fr => "Français",
            Self::It => "Italiano",
            Self::Ar => "العربية",
            Self::Ja => "日本語",
            Self::Zh => "中文 (简体)",
            Self::De => "Deutsch",
            Self::Ru => "Русский",
            Self::Ko => "한국어",
            Self::Hi => "हिन्दी",
            Self::Id => "Bahasa Indonesia",
            Self::Tr => "Türkçe",
            Self::Pl => "Polski",
            Self::Vi => "Tiếng Việt",
            Self::Th => "ไทย",
            Self::Nl => "Nederlands",
        }
    }

    pub const fn english_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Pt => "Portuguese",
            Self::Fr => "French",
            Self::It => "Italian",
            Self::Ar => "Arabic",
            Self::Ja => "Japanese",
            Self::Zh => "Chinese (Simplified)",
            Self::De => "German",
            Self::Ru => "Russian",
            Self::Ko => "Korean",
            Self::Hi => "Hindi",
            Self::Id => "Indonesian",
            Self::Tr => "Turkish",
            Self::Pl => "Polish",
            Self::Vi => "Vietnamese",
            Self::Th => "Thai",
            Self::Nl => "Dutch",
        }
    }

    pub const fn is_builtin(self) -> bool {
        matches!(self, Self::En | Self::Pt)
    }

    /// GitHub Releases asset filename for downloadable language packs.
    pub const fn asset_name(self) -> Option<&'static str> {
        match self {
            Self::En | Self::Pt => None,
            Self::Fr => Some("rigelcut-lang-fr.json"),
            Self::It => Some("rigelcut-lang-it.json"),
            Self::Ar => Some("rigelcut-lang-ar.json"),
            Self::Ja => Some("rigelcut-lang-ja.json"),
            Self::Zh => Some("rigelcut-lang-zh.json"),
            Self::De => Some("rigelcut-lang-de.json"),
            Self::Ru => Some("rigelcut-lang-ru.json"),
            Self::Ko => Some("rigelcut-lang-ko.json"),
            Self::Hi => Some("rigelcut-lang-hi.json"),
            Self::Id => Some("rigelcut-lang-id.json"),
            Self::Tr => Some("rigelcut-lang-tr.json"),
            Self::Pl => Some("rigelcut-lang-pl.json"),
            Self::Vi => Some("rigelcut-lang-vi.json"),
            Self::Th => Some("rigelcut-lang-th.json"),
            Self::Nl => Some("rigelcut-lang-nl.json"),
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        let primary = code.trim().split(['-', '_']).next().unwrap_or("");
        match primary.to_ascii_lowercase().as_str() {
            "en" => Some(Self::En),
            "pt" => Some(Self::Pt),
            "fr" => Some(Self::Fr),
            "it" => Some(Self::It),
            "ar" => Some(Self::Ar),
            "ja" => Some(Self::Ja),
            "zh" => Some(Self::Zh),
            "de" => Some(Self::De),
            "ru" => Some(Self::Ru),
            "ko" => Some(Self::Ko),
            "hi" => Some(Self::Hi),
            "id" => Some(Self::Id),
            "tr" => Some(Self::Tr),
            "pl" => Some(Self::Pl),
            "vi" => Some(Self::Vi),
            "th" => Some(Self::Th),
            "nl" => Some(Self::Nl),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LanguagePack {
    pub code: String,
    pub name: String,
    pub strings: HashMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct Catalog {
    language: Language,
    strings: HashMap<String, String>,
}

fn english_catalog() -> &'static HashMap<String, String> {
    static EN: OnceLock<HashMap<String, String>> = OnceLock::new();
    EN.get_or_init(|| {
        let pack: LanguagePack = serde_json::from_str(EN_JSON).expect("valid embedded en.json");
        pack.strings
    })
}

impl Catalog {
    pub fn builtin(lang: Language) -> Option<Self> {
        let json = match lang {
            Language::En => EN_JSON,
            Language::Pt => PT_JSON,
            _ => return None,
        };
        let pack: LanguagePack = serde_json::from_str(json).expect("valid embedded language pack");
        Some(Self { language: lang, strings: pack.strings })
    }

    pub fn from_pack_bytes(expected: Language, bytes: &[u8]) -> Result<Self, String> {
        let pack: LanguagePack = serde_json::from_slice(bytes)
            .map_err(|e| format!("Invalid language pack JSON: {e}"))?;
        if Language::from_code(&pack.code) != Some(expected) {
            return Err(format!(
                "Language pack code mismatch: expected '{}', got '{}'",
                expected.code(),
                pack.code
            ));
        }
        if pack.strings.is_empty() {
            return Err("Language pack contains no translations".into());
        }
        Ok(Self { language: expected, strings: pack.strings })
    }

    pub fn language(&self) -> Language {
        self.language
    }

    pub fn get<'a>(&'a self, key: &'a str) -> &'a str {
        if let Some(s) = self.strings.get(key)
            && !s.is_empty()
        {
            return s.as_str();
        }
        if let Some(s) = english_catalog().get(key) {
            return s.as_str();
        }
        key
    }

    pub fn fmt(&self, key: &str, args: &[(&str, &str)]) -> String {
        let mut out = self.get(key).to_string();
        for (name, value) in args {
            let token = format!("{{{name}}}");
            out = out.replace(&token, value);
        }
        out
    }
}

fn active_lock() -> &'static RwLock<Arc<Catalog>> {
    static ACTIVE: OnceLock<RwLock<Arc<Catalog>>> = OnceLock::new();
    ACTIVE.get_or_init(|| {
        RwLock::new(Arc::new(
            Catalog::builtin(Language::En).expect("built-in English catalog"),
        ))
    })
}

pub fn current_language() -> Language {
    active_lock().read().unwrap_or_else(|e| e.into_inner()).language()
}

pub fn set_catalog(catalog: Catalog) {
    let mut guard = active_lock().write().unwrap_or_else(|e| e.into_inner());
    *guard = Arc::new(catalog);
}

pub fn t(key: &str) -> String {
    let catalog = Arc::clone(&active_lock().read().unwrap_or_else(|e| e.into_inner()));
    catalog.get(key).to_string()
}

pub fn tf(key: &str, args: &[(&str, &str)]) -> String {
    let catalog = Arc::clone(&active_lock().read().unwrap_or_else(|e| e.into_inner()));
    catalog.fmt(key, args)
}

/// Translates a message that a core module produced in English, by matching it against the
/// `core.*` entries of the English catalog. Unknown text is returned unchanged.
pub fn core(message: &str) -> String {
    let catalog = Arc::clone(&active_lock().read().unwrap_or_else(|e| e.into_inner()));
    translate_core(&catalog, message)
}

fn translate_core(catalog: &Catalog, message: &str) -> String {
    static TEMPLATES: OnceLock<Vec<(&str, &str)>> = OnceLock::new();
    let templates = TEMPLATES.get_or_init(|| {
        let mut v: Vec<(&str, &str)> = english_catalog()
            .iter()
            .filter(|(key, _)| key.starts_with("core."))
            .map(|(key, english)| (key.as_str(), english.as_str()))
            .collect();
        // Exact messages first, then the most specific templates.
        v.sort_by_key(|&(key, english)| (!captures(english, english).is_some_and(|c| c.is_empty()), std::cmp::Reverse(english.len()), key));
        v
    });
    for &(key, english) in templates {
        let Some(found) = captures(english, message) else { continue };
        let values: Vec<(&str, String)> = found
            .into_iter()
            .map(|(name, value)| {
                if name.starts_with("t_") {
                    let parts: Vec<String> = value.split("; ").map(|part| translate_core(catalog, part)).collect();
                    (name, parts.join("; "))
                } else {
                    (name, value.to_string())
                }
            })
            .collect();
        let args: Vec<(&str, &str)> = values.iter().map(|(name, value)| (*name, value.as_str())).collect();
        return catalog.fmt(key, &args);
    }
    message.to_string()
}

/// Matches `message` against a template with `{name}` placeholders; other braces are literal.
fn captures<'a>(template: &'a str, message: &'a str) -> Option<Vec<(&'a str, &'a str)>> {
    let mut found = Vec::new();
    let mut message = message;
    let mut pending: Option<&str> = None;
    let mut literal_start = 0;
    let mut search = 0;
    while let Some(open) = template[search..].find('{').map(|i| i + search) {
        search = open + 1;
        let Some(close) = template[search..].find('}').map(|i| i + search) else { break };
        let name = &template[search..close];
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            continue;
        }
        let literal = &template[literal_start..open];
        match pending {
            None => message = message.strip_prefix(literal)?,
            Some(previous) => {
                let at = message.find(literal)?;
                found.push((previous, &message[..at]));
                message = &message[at + literal.len()..];
            }
        }
        pending = Some(name);
        literal_start = close + 1;
        search = literal_start;
    }
    let literal = &template[literal_start..];
    match pending {
        None => (message == literal).then_some(found),
        Some(previous) => {
            found.push((previous, message.strip_suffix(literal)?));
            Some(found)
        }
    }
}

pub fn packs_dir() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("rigelcut").join("lang"))
}

pub fn pack_path_in(dir: &Path, lang: Language) -> PathBuf {
    dir.join(format!("{}.json", lang.code()))
}

pub fn is_installed(lang: Language) -> bool {
    if lang.is_builtin() {
        return true;
    }
    packs_dir().is_some_and(|dir| pack_path_in(&dir, lang).is_file())
}

pub fn load_installed_in(dir: &Path, lang: Language) -> Result<Catalog, String> {
    if let Some(builtin) = Catalog::builtin(lang) {
        return Ok(builtin);
    }
    let path = pack_path_in(dir, lang);
    let bytes = fs::read(&path)
        .map_err(|e| format!("Could not read language pack {}: {e}", path.display()))?;
    Catalog::from_pack_bytes(lang, &bytes)
}

pub fn load_installed(lang: Language) -> Result<Catalog, String> {
    if let Some(builtin) = Catalog::builtin(lang) {
        return Ok(builtin);
    }
    let dir = packs_dir().ok_or_else(|| "Could not determine config directory".to_string())?;
    load_installed_in(&dir, lang)
}

pub fn save_pack_in(dir: &Path, lang: Language, bytes: &[u8]) -> Result<Catalog, String> {
    let catalog = Catalog::from_pack_bytes(lang, bytes)?;
    fs::create_dir_all(dir)
        .map_err(|e| format!("Could not create language pack directory: {e}"))?;
    let path = pack_path_in(dir, lang);
    crate::model::write_atomic(&path, bytes)
        .map_err(|e| format!("Could not save language pack {}: {e}", path.display()))?;
    Ok(catalog)
}

/// Activate `lang` if built-in or already installed locally.
/// Returns `Ok(lang)` on success, or `Err(reason)` leaving the current language unchanged.
pub fn activate_installed(lang: Language) -> Result<Language, String> {
    let catalog = load_installed(lang)?;
    set_catalog(catalog);
    Ok(lang)
}

/// Initialize the active language from `settings.language`. Falls back to English
/// if the saved language is unknown or its downloaded pack is missing/corrupt.
pub fn init_from_code(code: &str) -> Language {
    let lang = Language::from_code(code).unwrap_or(Language::En);
    if activate_installed(lang).is_ok() {
        return lang;
    }
    let en = Catalog::builtin(Language::En).expect("built-in English catalog");
    set_catalog(en);
    Language::En
}

#[cfg(feature = "desktop")]
pub mod download {
    use std::fs;
    use std::io;
    use std::path::Path;
    use std::process::{Command, Output};
    use std::sync::mpsc::Receiver;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{Catalog, Language, MAX_PACK_SIZE, packs_dir, save_pack_in};
    use crate::updater::{self, Asset, Release};

    fn version_release_api() -> String {
        format!(
            "https://api.github.com/repos/Elektron2S/rigelcut/releases/tags/v{}",
            updater::VERSION
        )
    }

    fn select_pack_asset(release: &Release, lang: Language) -> Option<&Asset> {
        let name = lang.asset_name()?;
        release.assets.iter().find(|a| a.name == name)
    }

    fn validate_pack_asset(tag: &str, asset: &Asset, expected_name: &str) -> Result<(), String> {
        if asset.name != expected_name
            || asset.browser_download_url
                != updater::release_url("download", tag, Some(&asset.name)).as_str()
            || asset.size == 0
            || asset.size > MAX_PACK_SIZE
        {
            return Err(format!(
                "Unexpected language pack asset metadata for {}",
                asset.name
            ));
        }
        Ok(())
    }

    pub(crate) fn fetch_language_pack_with(
        lang: Language,
        dir: &Path,
        mut run: impl FnMut(&mut Command) -> io::Result<Output>,
    ) -> Result<Catalog, String> {
        if let Some(builtin) = Catalog::builtin(lang) {
            return Ok(builtin);
        }
        let expected_name = lang
            .asset_name()
            .ok_or_else(|| format!("Language '{}' is built-in", lang.code()))?;

        // Try the release matching this app version first; fall back to the latest release.
        let version_api = version_release_api();
        let mut last_error: Option<String> = None;
        let mut found: Option<(String, Asset)> = None;

        for api_url in [version_api.as_str(), updater::RELEASE_API] {
            match updater::transfer(api_url, None, &mut run)
                .and_then(|bytes| updater::parse_release(&bytes))
            {
                Ok(release) => {
                    if let Some(asset) = select_pack_asset(&release, lang) {
                        found = Some((
                            release.tag_name.clone(),
                            Asset {
                                name: asset.name.clone(),
                                browser_download_url: asset.browser_download_url.clone(),
                                size: asset.size,
                            },
                        ));
                        break;
                    }
                    last_error = Some(format!(
                        "Release {} does not include the {} language pack ({expected_name}).",
                        release.tag_name,
                        lang.native_name()
                    ));
                }
                Err(err) => {
                    last_error = Some(err);
                }
            }
        }

        let (tag, asset) = found.ok_or_else(|| {
            last_error.unwrap_or_else(|| {
                format!(
                    "Could not find {} language pack ({expected_name}) in GitHub Releases.",
                    lang.native_name()
                )
            })
        })?;

        validate_pack_asset(&tag, &asset, expected_name)?;

        fs::create_dir_all(dir)
            .map_err(|e| format!("Could not create language pack directory: {e}"))?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp = dir.join(format!(
            ".{}.download-{}-{stamp}.tmp",
            lang.code(),
            std::process::id()
        ));

        let dl_result = updater::transfer(
            &asset.browser_download_url,
            Some((&tmp, asset.size)),
            &mut run,
        );
        if let Err(err) = dl_result {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }

        let bytes = match fs::read(&tmp) {
            Ok(b) => {
                let _ = fs::remove_file(&tmp);
                b
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return Err(format!("Could not read downloaded language pack: {e}"));
            }
        };
        if bytes.len() as u64 != asset.size {
            return Err("Downloaded language pack size does not match the release".into());
        }
        save_pack_in(dir, lang, &bytes)
    }

    pub fn download_language_pack(
        lang: Language,
        repaint: impl FnOnce() + Send + 'static,
    ) -> Receiver<Result<Catalog, String>> {
        updater::worker(
            move || {
                let dir =
                    packs_dir().ok_or_else(|| "Could not determine config directory".to_string())?;
                fetch_language_pack_with(lang, &dir, Command::output)
            },
            repaint,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn extract_placeholders(s: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = s;
        while let Some(start) = rest.find('{') {
            rest = &rest[start + 1..];
            if let Some(end) = rest.find('}') {
                let name = &rest[..end];
                if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    out.insert(name.to_string());
                }
                rest = &rest[end + 1..];
            } else {
                break;
            }
        }
        out
    }

    #[test]
    fn language_codes_roundtrip_and_handle_region_tags() {
        for lang in Language::ALL {
            assert_eq!(Language::from_code(lang.code()), Some(lang));
        }
        for lang in Language::DOWNLOADABLE {
            assert!(!lang.is_builtin());
            assert_eq!(lang.asset_name().unwrap(), format!("rigelcut-lang-{}.json", lang.code()));
        }
        assert_eq!(Language::from_code("pt-BR"), Some(Language::Pt));
        assert_eq!(Language::from_code("pt_PT"), Some(Language::Pt));
        assert_eq!(Language::from_code("zh-Hans"), Some(Language::Zh));
        assert_eq!(Language::from_code("zh_CN"), Some(Language::Zh));
        assert_eq!(Language::from_code("FR"), Some(Language::Fr));
        assert_eq!(Language::from_code("unknown"), None);
    }

    #[test]
    fn all_locale_files_match_english_keys_and_placeholders() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("locales");
        let en_bytes = fs::read(root.join("en.json")).expect("read locales/en.json");
        let en: LanguagePack = serde_json::from_slice(&en_bytes).expect("parse locales/en.json");
        assert_eq!(en.code, "en");
        assert!(!en.strings.is_empty());
        let en_keys: BTreeSet<&String> = en.strings.keys().collect();

        for lang in Language::ALL {
            let file = root.join(format!("{}.json", lang.code()));
            let bytes = fs::read(&file).unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
            let pack: LanguagePack = serde_json::from_slice(&bytes)
                .unwrap_or_else(|e| panic!("parse {}: {e}", file.display()));
            assert_eq!(pack.code, lang.code(), "wrong code in {}", file.display());
            assert_eq!(
                pack.name,
                lang.native_name(),
                "wrong native name in {}",
                file.display()
            );

            let keys: BTreeSet<&String> = pack.strings.keys().collect();
            let missing: Vec<_> = en_keys.difference(&keys).collect();
            let extra: Vec<_> = keys.difference(&en_keys).collect();
            assert!(
                missing.is_empty(),
                "{} is missing keys: {missing:?}",
                file.display()
            );
            assert!(
                extra.is_empty(),
                "{} has unknown extra keys: {extra:?}",
                file.display()
            );

            for (k, v) in &pack.strings {
                assert!(
                    !v.trim().is_empty(),
                    "{} has empty translation for '{k}'",
                    file.display()
                );
                let expected_ph = extract_placeholders(&en.strings[k]);
                let actual_ph = extract_placeholders(v);
                assert_eq!(
                    actual_ph, expected_ph,
                    "{} placeholder mismatch for '{k}': expected {expected_ph:?}, got {actual_ph:?}",
                    file.display()
                );
            }
        }
    }

    #[test]
    fn partial_pack_falls_back_to_english_and_formats_placeholders() {
        let json = serde_json::json!({
            "code": "fr",
            "name": "Français",
            "strings": {
                "menu.file": "Fichier",
                "about.up_to_date": "À jour (v{version})"
            }
        });
        let catalog =
            Catalog::from_pack_bytes(Language::Fr, json.to_string().as_bytes()).unwrap();
        assert_eq!(catalog.get("menu.file"), "Fichier");
        assert_eq!(catalog.get("menu.help"), "Help");
        assert_eq!(catalog.get("nonexistent.key"), "nonexistent.key");
        assert_eq!(
            catalog.fmt("about.up_to_date", &[("version", "0.7.3")]),
            "À jour (v0.7.3)"
        );
    }

    #[test]
    fn save_and_load_pack_in_directory() {
        let dir = std::env::temp_dir().join(format!("rigelcut-i18n-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let pack = serde_json::json!({
            "code": "ja",
            "name": "日本語",
            "strings": { "menu.file": "ファイル" }
        });
        let bytes = serde_json::to_vec(&pack).unwrap();
        let saved = save_pack_in(&dir, Language::Ja, &bytes).unwrap();
        assert_eq!(saved.get("menu.file"), "ファイル");

        let loaded = load_installed_in(&dir, Language::Ja).unwrap();
        assert_eq!(loaded.get("menu.file"), "ファイル");

        // Reject mismatched language code
        assert!(save_pack_in(&dir, Language::Fr, &bytes).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn download_falls_back_to_latest_release_and_caches_pack() {
        use std::process::{ExitStatus, Output};

        fn status(code: i32) -> ExitStatus {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                ExitStatus::from_raw(code << 8)
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::ExitStatusExt;
                ExitStatus::from_raw(code as u32)
            }
        }

        let dir = std::env::temp_dir().join(format!("rigelcut-i18n-dl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let pack_bytes = serde_json::to_vec(&serde_json::json!({
            "code": "it",
            "name": "Italiano",
            "strings": { "menu.file": "File", "menu.help": "Aiuto" }
        }))
        .unwrap();

        let latest_release = serde_json::json!({
            "tag_name": "v0.7.4",
            "html_url": "https://github.com/Elektron2S/rigelcut/releases/tag/v0.7.4",
            "assets": [{
                "name": "rigelcut-lang-it.json",
                "browser_download_url": "https://github.com/Elektron2S/rigelcut/releases/download/v0.7.4/rigelcut-lang-it.json",
                "size": pack_bytes.len()
            }]
        })
        .to_string()
        .into_bytes();

        let mut urls_seen = Vec::new();
        let catalog = download::fetch_language_pack_with(Language::It, &dir, |cmd| {
            let args: Vec<String> = cmd
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let url = args.last().cloned().unwrap_or_default();
            urls_seen.push(url.clone());

            if url.contains("/releases/tags/v") {
                return Ok(Output {
                    status: status(22),
                    stdout: vec![],
                    stderr: b"HTTP 404".to_vec(),
                });
            }
            if url.ends_with("/releases/latest") {
                return Ok(Output {
                    status: status(0),
                    stdout: latest_release.clone(),
                    stderr: vec![],
                });
            }
            if url.ends_with("/rigelcut-lang-it.json") {
                if let Some(pos) = args.iter().position(|a| a == "-o" || a == "-O") {
                    fs::write(&args[pos + 1], &pack_bytes).unwrap();
                }
                return Ok(Output {
                    status: status(0),
                    stdout: vec![],
                    stderr: vec![],
                });
            }
            panic!("unexpected URL: {url}");
        })
        .unwrap();

        assert_eq!(catalog.language(), Language::It);
        assert_eq!(catalog.get("menu.help"), "Aiuto");
        assert!(pack_path_in(&dir, Language::It).is_file());
        assert_eq!(urls_seen.len(), 3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_translation_key_used_in_the_sources_exists_in_english() {
        fn visit(dir: &Path, english: &HashMap<String, String>, missing: &mut BTreeSet<String>) {
            let namespaces: BTreeSet<&str> = english.keys().filter_map(|key| key.split_once('.')).map(|(ns, _)| ns).collect();
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(&path, english, missing);
                    continue;
                }
                if path.extension().is_none_or(|ext| ext != "rs") || path.ends_with("i18n.rs") {
                    continue;
                }
                let source = fs::read_to_string(&path).unwrap();
                for call in ["i18n::t(", "i18n::tf("] {
                    for rest in source.split(call).skip(1) {
                        if let Some((key, _)) = rest.trim_start().strip_prefix('"').and_then(|r| r.split_once('"'))
                            && !english.contains_key(key)
                        {
                            missing.insert(format!("{}: {key}", path.display()));
                        }
                    }
                }
                // Keys held in constants or returned by functions and translated later.
                for literal in source.split('"') {
                    let Some((namespace, name)) = literal.split_once('.') else { continue };
                    if namespaces.contains(namespace)
                        && !name.is_empty()
                        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.')
                        && !["json", "gcode", "svg", "rcut", "run"].contains(&name)
                        && !english.contains_key(literal)
                    {
                        missing.insert(format!("{}: {literal}", path.display()));
                    }
                }
            }
        }

        let mut missing = BTreeSet::new();
        visit(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), english_catalog(), &mut missing);
        assert!(missing.is_empty(), "keys missing from locales/en.json: {missing:#?}");
    }

    #[test]
    fn core_messages_are_translated_in_every_locale() {
        let locales = Path::new(env!("CARGO_MANIFEST_DIR")).join("locales");
        for lang in [Language::En, Language::Pt].into_iter().chain(Language::DOWNLOADABLE) {
            let text = fs::read_to_string(locales.join(format!("{}.json", lang.code()))).unwrap();
            let file: LanguagePack = serde_json::from_str(&text).unwrap();
            let catalog = Catalog { language: lang, strings: file.strings };
            for (key, english) in english_catalog().iter().filter(|(key, _)| key.starts_with("core.")) {
                let message = english.replace("{t_", "{").replace('{', "<").replace('}', ">");
                if message == *english {
                    let translated = translate_core(&catalog, english);
                    assert_eq!(translated, catalog.get(key), "{}: {key}", lang.code());
                }
            }
            for name in ["job", "frame", "job (resumed)"] {
                let translated = translate_core(&catalog, &format!("Starting {name} (12 lines)"));
                assert!(translated.contains("12"), "{}: {translated}", lang.code());
                if lang != Language::En {
                    assert_ne!(translated, format!("Starting {name} (12 lines)"), "{}", lang.code());
                }
            }
        }
    }

    #[test]
    fn core_translation_fills_captures_and_keeps_unknown_text() {
        let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("locales/pt.json")).unwrap();
        let file: LanguagePack = serde_json::from_str(&text).unwrap();
        let catalog = Catalog { language: Language::Pt, strings: file.strings };

        let renamed = translate_core(&catalog, "a preset named \"Ply {3}\" already exists");
        assert!(renamed.contains("Ply {3}") && !renamed.contains("already exists"), "{renamed}");
        let finished = translate_core(&catalog, "Frame complete");
        assert!(finished.contains(catalog.get("core.job.frame")) && !finished.contains("complete"), "{finished}");
        assert_eq!(translate_core(&catalog, "not a material preset file (expected {\"presets\": [...]})"), catalog.get("core.preset.not_file"));
        assert_eq!(translate_core(&catalog, "error:9 from controller ??"), "error:9 from controller ??");
        assert_eq!(captures("{a} of {b}", "1 of 2"), Some(vec![("a", "1"), ("b", "2")]));
        assert_eq!(captures("{a} of {b}", "1 in 2"), None);
    }
}
