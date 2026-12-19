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
                path: "~/Library.bib".into(),
                automatic: true,
            }],
            attachments: Attachments::default(),
            backups: Backups::default(),
            downloads: Downloads::default(),
            viewers: BTreeMap::new(),
            clipboard: Clipboard::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Downloads {
    pub on_identifier_import: bool,
    pub providers: Vec<String>,
    pub scihub_url: String,
}

impl Default for Downloads {
    fn default() -> Self {
        Self {
            on_identifier_import: true,
            providers: vec!["first_party".into(), "scihub".into()],
            scihub_url: "https://sci-hub.se".into(),
        }
    }
}

impl Default for Attachments {
    fn default() -> Self {
        Self {
            directory: "~/Library".into(),
            filename: "{title} - {authors} ({year})".into(),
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
        if providers.iter().any(|p| p == "scihub")
            && !url::Url::parse(&config.downloads.scihub_url).is_ok_and(|url| {
                url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.path() == "/"
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
        {
            return Err(Error::config(
                "downloads.scihub_url must be an HTTPS origin",
            ));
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
            paths.expand("~/Library.bib").unwrap(),
            Path::new("/home/ada/Library.bib")
        );
        assert!(paths.expand("Library.bib").is_err());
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
}
