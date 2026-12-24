//! XDG locations and `config.toml`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::ValueEnum;
use serde::Deserialize;

use crate::error::{Error, Kind, Result};

#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
}

impl Paths {
    pub fn from_env() -> Result<Self> {
        Self::resolve(|name| std::env::var_os(name))
    }

    /// The XDG specification says to ignore relative paths.
    pub fn resolve(get: impl Fn(&str) -> Option<OsString>) -> Result<Self> {
        let absolute = |name: &str| {
            get(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        let home = absolute("HOME").ok_or_else(|| {
            Error::new(
                Kind::Failure,
                "no_home",
                "HOME must be set to an absolute path",
            )
        })?;
        Ok(Self {
            config_dir: absolute("XDG_CONFIG_HOME")
                .unwrap_or_else(|| home.join(".config"))
                .join("foli"),
            data_dir: absolute("XDG_DATA_HOME")
                .unwrap_or_else(|| home.join(".local/share"))
                .join("foli"),
            state_dir: absolute("XDG_STATE_HOME")
                .unwrap_or_else(|| home.join(".local/state"))
                .join("foli"),
            home,
        })
    }

    pub fn database(&self) -> PathBuf {
        self.data_dir.join("library.sqlite3")
    }

    pub fn lock_file(&self) -> PathBuf {
        self.data_dir.join("library.lock")
    }

    /// Where the browser saves files: the configured folder, the XDG download folder from
    /// `user-dirs.dirs`, or `~/Downloads`.
    pub fn browser_downloads(&self, configured: Option<&str>) -> Result<PathBuf> {
        if let Some(path) = configured {
            return self.expand(path);
        }
        let text = self
            .config_dir
            .parent()
            .and_then(|config| std::fs::read_to_string(config.join("user-dirs.dirs")).ok())
            .unwrap_or_default();
        Ok(user_download_dir(&text, &self.home).unwrap_or_else(|| self.home.join("Downloads")))
    }

    pub fn backups(&self) -> PathBuf {
        self.data_dir.join("backups")
    }

    /// Expand `~/` in a configured path. Relative paths would depend on the working directory.
    pub fn expand(&self, path: &str) -> Result<PathBuf> {
        if let Some(rest) = path.strip_prefix("~/") {
            return Ok(self.home.join(rest));
        }
        let path = Path::new(path);
        if path.is_absolute() {
            Ok(path.to_path_buf())
        } else {
            Err(Error::config(format!(
                "'{}' must be absolute or start with ~/",
                path.display()
            )))
        }
    }
}

/// A line such as `XDG_DOWNLOAD_DIR="$HOME/Downloads"`, as written by `xdg-user-dirs-update`.
fn user_download_dir(text: &str, home: &Path) -> Option<PathBuf> {
    text.lines().find_map(|line| {
        let value = line.trim().strip_prefix("XDG_DOWNLOAD_DIR=")?;
        let value = value.strip_prefix('"')?.strip_suffix('"')?;
        let path = match value.strip_prefix("$HOME") {
            Some(rest) => home.join(rest.trim_start_matches('/')),
            None => PathBuf::from(value),
        };
        path.is_absolute().then_some(path)
    })
}

/// Where the whole library is exported unless the configuration lists other exports.
pub const DEFAULT_EXPORT: &str = "~/Library/references.bib";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Biblatex,
    Bibtex,
    #[serde(rename = "csl-json")]
    #[value(name = "csl-json", alias = "csl")]
    CslJson,
    Ris,
    #[value(alias = "formatted")]
    Text,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Self::Biblatex => "biblatex",
            Self::Bibtex => "bibtex",
            Self::CslJson => "csl-json",
            Self::Ris => "ris",
            Self::Text => "text",
        }
    }
    pub const ALL: [Self; 5] = [
        Self::Biblatex,
        Self::Bibtex,
        Self::CslJson,
        Self::Ris,
        Self::Text,
    ];
}

/// The colors of the interactive interface. `CatppuccinMocha` expects a dark background.
/// `Terminal` uses the terminal's own palette, so it suits light backgrounds too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    #[default]
    CatppuccinMocha,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    #[default]
    All,
}

/// Unknown top-level sections are ignored: later milestones add more of them.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub lock_timeout_ms: u64,
    pub citekeys: Citekeys,
    pub exports: Vec<ExportProfile>,
    pub attachments: Attachments,
    pub backups: Backups,
    pub downloads: Downloads,
    /// Commands by lowercase file extension, plus `default`.
    pub viewers: BTreeMap<String, CommandLine>,
    pub clipboard: Clipboard,
    pub theme: Theme,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Backups {
    pub directory: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Attachments {
    pub directory: String,
    pub filename: String,
    /// More places with files, by name. Foli links to files there but never changes them.
    pub folders: BTreeMap<String, String>,
}

/// The attachment directory and the named folders as absolute paths.
#[derive(Debug, Clone)]
pub struct Folders {
    main: PathBuf,
    named: BTreeMap<String, PathBuf>,
}

impl Folders {
    /// Where Foli puts copies and downloads.
    pub fn main(&self) -> &Path {
        &self.main
    }

    /// The empty name stands for the main directory. `None` if the folder is not configured.
    pub fn get(&self, name: &str) -> Option<&Path> {
        if name.is_empty() {
            Some(&self.main)
        } else {
            self.named.get(name).map(PathBuf::as_path)
        }
    }

    pub fn named(&self) -> &BTreeMap<String, PathBuf> {
        &self.named
    }

    /// Every folder with its name, starting with the main directory.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Path)> {
        let named = self.named.iter();
        std::iter::once(("", self.main.as_path()))
            .chain(named.map(|(name, path)| (name.as_str(), path.as_path())))
    }
}

/// Folder names are also directory names in backups.
pub(crate) fn valid_folder_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl Attachments {
    /// Each file must have one address, so folders may not contain each other.
    pub fn resolve(&self, paths: &Paths) -> Result<Folders> {
        let main = paths.expand(&self.directory)?;
        let mut named: BTreeMap<String, PathBuf> = BTreeMap::new();
        for (name, path) in &self.folders {
            if !valid_folder_name(name) {
                return Err(Error::config(format!(
                    "attachments.folders: '{name}' may only contain letters, digits, '-' and '_'"
                )));
            }
            let path = paths.expand(path)?;
            let others = named.iter().map(|(name, path)| (name.as_str(), path));
            for (other, existing) in std::iter::once(("directory", &main)).chain(others) {
                if path.starts_with(existing) || existing.starts_with(&path) {
                    return Err(Error::config(format!(
                        "attachments.folders: '{name}' overlaps '{other}'; \
                         use folders that do not contain each other"
                    )));
                }
            }
            named.insert(name.clone(), path);
        }
        Ok(Folders { main, named })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Clipboard {
    /// Receives the text on standard input. Platform tools are tried when absent.
    pub command: Option<CommandLine>,
    /// Citation copied from the TUI; `{keys}` stands for the comma-separated keys.
    pub citation: String,
}

/// A program on its own, or a program with arguments. No shell is involved.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum CommandLine {
    Program(String),
    Words(Vec<String>),
}

impl CommandLine {
    pub fn words(&self) -> Vec<String> {
        match self {
            Self::Program(program) => vec![program.clone()],
            Self::Words(words) => words.clone(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Citekeys {
    pub formula: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportProfile {
    #[serde(default)]
    pub scope: Option<Scope>,
    pub collection: Option<String>,
    pub format: Format,
    pub path: String,
    #[serde(default = "enabled")]
    pub automatic: bool,
}

fn enabled() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            lock_timeout_ms: 5000,
            citekeys: Citekeys::default(),
            exports: vec![ExportProfile {
                scope: Some(Scope::All),
                collection: None,
                format: Format::Biblatex,
                path: DEFAULT_EXPORT.into(),
                automatic: true,
            }],
            attachments: Attachments::default(),
            backups: Backups::default(),
            downloads: Downloads::default(),
            viewers: BTreeMap::new(),
            clipboard: Clipboard::default(),
            theme: Theme::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Downloads {
    pub on_identifier_import: bool,
    pub providers: Vec<String>,
    /// Mirrors tried in order. `scihub_url`, a single origin, is the earlier name.
    #[serde(alias = "scihub_url", deserialize_with = "one_or_more")]
    pub scihub_urls: Vec<String>,
    /// Open the browser extension once every provider has failed, if Sci-Hub is one of them.
    pub scihub_extension: bool,
    /// The folder a browser download watches. By default the XDG download folder.
    pub browser_directory: Option<String>,
}

/// A list, or a single string standing for a list of one.
fn one_or_more<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMore {
        One(String),
        More(Vec<String>),
    }
    Ok(match OneOrMore::deserialize(deserializer)? {
        OneOrMore::One(url) => vec![url],
        OneOrMore::More(urls) => urls,
    })
}

impl Downloads {
    pub(crate) fn providers_for(&self, requested: Option<&str>) -> Result<&[String]> {
        let Some(name) = requested else {
            return Ok(&self.providers);
        };
        self.providers
            .iter()
            .find(|p| p.as_str() == name)
            .map(std::slice::from_ref)
            .ok_or_else(|| {
                Error::config(format!(
                    "Download provider '{name}' is not enabled in downloads.providers"
                ))
            })
    }
}

impl Default for Downloads {
    fn default() -> Self {
        Self {
            on_identifier_import: true,
            providers: vec!["first_party".into(), "scihub".into()],
            scihub_urls: vec!["https://sci-hub.st".into(), "https://sci-hub.se".into()],
            scihub_extension: true,
            browser_directory: None,
        }
    }
}

impl Default for Attachments {
    fn default() -> Self {
        Self {
            directory: "~/Library".into(),
            filename: "{title} - {authors} ({year})".into(),
            folders: BTreeMap::new(),
        }
    }
}

impl Default for Clipboard {
    fn default() -> Self {
        Self {
            command: None,
            citation: "\\cite{{keys}}".into(),
        }
    }
}

impl Default for Citekeys {
    fn default() -> Self {
        Self {
            formula: "auth.lower + shorttitle(3,3) + year".into(),
        }
    }
}

impl Config {
    /// Defaults apply when the file does not exist.
    pub fn load(paths: &Paths) -> Result<Self> {
        let path = paths.config_dir.join("config.toml");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => {
                return Err(Error::io(format!("cannot read {}", path.display()), &error));
            }
        };
        let config: Self = toml::from_str(&text)
            .map_err(|error| Error::config(format!("{}: {error}", path.display())))?;
        for profile in &config.exports {
            if let Some(name) = &profile.collection {
                if profile.scope.is_some() {
                    return Err(Error::config(
                        "Choose either scope or collection for an export profile",
                    ));
                }
                crate::model::label(name, true)?;
            }
            if profile.automatic && !matches!(profile.format, Format::Biblatex | Format::Bibtex) {
                return Err(Error::config(
                    "Automatic profiles require biblatex or bibtex",
                ));
            }
        }
        config.attachments.resolve(paths)?;
        let providers = &config.downloads.providers;
        for (index, name) in providers.iter().enumerate() {
            if !matches!(name.as_str(), "first_party" | "scihub")
                || providers[..index].contains(name)
            {
                return Err(Error::config(format!(
                    "unknown or repeated download provider: {name}"
                )));
            }
        }
        if providers.iter().any(|p| p == "scihub") {
            let urls = &config.downloads.scihub_urls;
            if urls.is_empty() {
                return Err(Error::config(
                    "downloads.scihub_urls needs at least one mirror while scihub is a provider",
                ));
            }
            for (index, mirror) in urls.iter().enumerate() {
                let origin = url::Url::parse(mirror).is_ok_and(|url| {
                    url.scheme() == "https"
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.path() == "/"
                        && url.query().is_none()
                        && url.fragment().is_none()
                });
                if !origin || urls[..index].contains(mirror) {
                    return Err(Error::config(format!(
                        "downloads.scihub_urls must list distinct HTTPS origins: {mirror}"
                    )));
                }
            }
        }
        Ok(config)
    }

    pub fn lock_timeout(&self) -> Duration {
        Duration::from_millis(self.lock_timeout_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_variables_override_home_and_relative_ones_are_ignored() {
        let paths = Paths::resolve(|name| match name {
            "HOME" => Some("/home/ada".into()),
            "XDG_CONFIG_HOME" => Some("/cfg".into()),
            "XDG_DATA_HOME" => Some("relative".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(paths.config_dir, Path::new("/cfg/foli"));
        assert_eq!(paths.data_dir, Path::new("/home/ada/.local/share/foli"));
        assert_eq!(
            paths.expand(DEFAULT_EXPORT).unwrap(),
            Path::new("/home/ada/Library/references.bib")
        );
        assert!(paths.expand("references.bib").is_err());
        assert!(Paths::resolve(|_| None).is_err());
    }

    #[test]
    fn partial_configuration_keeps_defaults() {
        let config: Config = toml::from_str("[citekeys]\nformula = \"auth\"").unwrap();
        assert_eq!(config.citekeys.formula, "auth");
        assert_eq!(config.exports.len(), 1);
        assert!(toml::from_str::<Config>("[citekeys]\nformla = \"auth\"").is_err());
    }

    #[test]
    fn themes_are_named_in_kebab_case() {
        assert_eq!(Config::default().theme, Theme::CatppuccinMocha);
        let config: Config = toml::from_str("theme = \"terminal\"").unwrap();
        assert_eq!(config.theme, Theme::Terminal);
        assert!(toml::from_str::<Config>("theme = \"mocha\"").is_err());
    }

    #[test]
    fn fallback_mirrors_are_a_list_and_accept_the_earlier_single_origin() {
        let default = Config::default().downloads.scihub_urls;
        assert_eq!(default, ["https://sci-hub.st", "https://sci-hub.se"]);
        let list: Config =
            toml::from_str("[downloads]\nscihub_urls = [\"https://a.test\", \"https://b.test\"]")
                .unwrap();
        assert_eq!(
            list.downloads.scihub_urls,
            ["https://a.test", "https://b.test"]
        );
        let single: Config =
            toml::from_str("[downloads]\nscihub_url = \"https://a.test\"").unwrap();
        assert_eq!(single.downloads.scihub_urls, ["https://a.test"]);

        let home = tempfile::tempdir().unwrap();
        let paths = Paths::resolve(|name| (name == "HOME").then(|| home.path().into())).unwrap();
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        let load = |downloads: &str| {
            std::fs::write(
                paths.config_dir.join("config.toml"),
                format!("[downloads]\n{downloads}"),
            )
            .unwrap();
            Config::load(&paths).map(|config| config.downloads.scihub_urls)
        };
        assert_eq!(
            load("scihub_url = \"https://a.test\"").unwrap(),
            ["https://a.test"]
        );
        assert!(load("scihub_urls = []").is_err());
        assert!(load("scihub_urls = [\"https://a.test\", \"https://a.test\"]").is_err());
        assert!(load("scihub_urls = [\"https://a.test\", \"http://b.test\"]").is_err());
        assert!(load("scihub_urls = [\"https://a.test/path\"]").is_err());
        // Mirrors do not matter when the fallback is off.
        assert!(load("providers = [\"first_party\"]\nscihub_urls = []").is_ok());
    }

    #[test]
    fn browser_downloads_use_the_setting_then_the_xdg_folder() {
        let home = Path::new("/home/ada");
        let text = "# comment\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Téléchargements\"\n";
        assert_eq!(
            user_download_dir(text, home).unwrap(),
            Path::new("/home/ada/Téléchargements")
        );
        let absolute = "XDG_DOWNLOAD_DIR=\"/data/incoming\"";
        assert_eq!(
            user_download_dir(absolute, home).unwrap(),
            Path::new("/data/incoming")
        );
        assert!(user_download_dir("XDG_DOWNLOAD_DIR=\"relative\"", home).is_none());
        assert!(user_download_dir("", home).is_none());

        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::resolve(|name| (name == "HOME").then(|| dir.path().into())).unwrap();
        assert_eq!(
            paths.browser_downloads(None).unwrap(),
            dir.path().join("Downloads")
        );
        std::fs::create_dir_all(dir.path().join(".config")).unwrap();
        std::fs::write(
            dir.path().join(".config/user-dirs.dirs"),
            "XDG_DOWNLOAD_DIR=\"$HOME/dl\"",
        )
        .unwrap();
        assert_eq!(
            paths.browser_downloads(None).unwrap(),
            dir.path().join("dl")
        );
        assert_eq!(
            paths.browser_downloads(Some("~/Inbox")).unwrap(),
            dir.path().join("Inbox")
        );
        assert!(paths.browser_downloads(Some("Inbox")).is_err());
    }

    #[test]
    fn commands_are_a_program_or_a_list_of_words() {
        let config: Config = toml::from_str(
            "[viewers]\npdf = \"zathura\"\ndefault = [\"open with\", \"{path}\"]\n[clipboard]\ncommand = [\"xclip\", \"-i\"]",
        )
        .unwrap();
        assert_eq!(config.viewers["pdf"].words(), ["zathura"]);
        assert_eq!(config.viewers["default"].words(), ["open with", "{path}"]);
        assert_eq!(config.clipboard.command.unwrap().words(), ["xclip", "-i"]);
        assert_eq!(config.clipboard.citation, "\\cite{{keys}}");
        assert_eq!(config.attachments.directory, "~/Library");
    }

    #[test]
    fn attachment_folders_have_plain_names_and_do_not_overlap() {
        let paths = Paths::resolve(|name| (name == "HOME").then(|| "/home/me".into())).unwrap();
        let resolve = |folders: &str| {
            let text = format!("[attachments.folders]\n{folders}");
            let config: Config = toml::from_str(&text).unwrap();
            config.attachments.resolve(&paths)
        };
        let folders = resolve("books = \"~/Books\"\nscans_2 = \"/mnt/Library\"").unwrap();
        let all: Vec<_> = folders.iter().collect();
        assert_eq!(
            all,
            [
                ("", Path::new("/home/me/Library")),
                ("books", Path::new("/home/me/Books")),
                ("scans_2", Path::new("/mnt/Library")),
            ]
        );
        assert!(folders.get("other").is_none());
        // A shared prefix of the name is not a shared folder.
        resolve("more = \"~/Library 2\"").unwrap();
        for bad in [
            "\"a/b\" = \"~/Books\"",
            "\"\" = \"~/Books\"",
            "\"..\" = \"~/Books\"",
            "books = \"Books\"",
            "books = \"~/Library/Books\"",
            "books = \"~/Library/\"",
            "home = \"~/\"",
            "a = \"~/Books\"\nb = \"~/Books/old\"",
        ] {
            assert_eq!(resolve(bad).unwrap_err().code, "invalid_config", "{bad}");
        }
    }
}
