#[doc = "Relative location of the project configuration file inside a workspace."]
pub const PROJECT_CONFIG_RELATIVE: &str = "config/toriimcp/torii.toml";

#[doc = "Environment variable that overrides configuration discovery."]
pub const CONFIG_ENV: &str = "TORII_CONFIG";

#[doc = "Directory name used below the user configuration directory."]
pub const GLOBAL_CONFIG_DIR: &str = "toriimcp";

#[doc = "File name of the main configuration file."]
pub const CONFIG_FILE_NAME: &str = "torii.toml";

#[doc = "Failure modes of configuration file discovery."]
#[derive(Debug)]
pub enum ConfigDiscoveryError {
    #[doc = "An explicitly requested configuration file does not exist."]
    ExplicitMissing { path: std::path::PathBuf },
    #[doc = "The TORII_CONFIG environment variable points at a missing file."]
    EnvironmentMissing { path: std::path::PathBuf },
    #[doc = "No configuration file was found in any candidate location."]
    NotFound { searched: Vec<std::path::PathBuf> },
    #[doc = "The current directory could not be determined."]
    CurrentDirectory { source: std::io::Error },
}

impl std::fmt::Display for ConfigDiscoveryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExplicitMissing { path } => write!(
                formatter,
                "the configuration file passed with --config does not exist: {}",
                path.display()
            ),
            Self::EnvironmentMissing { path } => write!(
                formatter,
                "the configuration file referenced by {} does not exist: {}",
                CONFIG_ENV,
                path.display()
            ),
            Self::NotFound { searched } => {
                writeln!(formatter, "no configuration file found; searched:")?;
                for path in searched {
                    writeln!(formatter, "  {}", path.display())?;
                }
                write!(
                    formatter,
                    "pass --config, set {}, or create one of the paths above",
                    CONFIG_ENV
                )
            }
            Self::CurrentDirectory { source } => {
                write!(
                    formatter,
                    "cannot determine the current directory: {source}"
                )
            }
        }
    }
}

impl std::error::Error for ConfigDiscoveryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::CurrentDirectory { source } => Some(source),
            _ => None,
        }
    }
}

#[doc = "Resolve the configuration file to load."]
#[doc = ""]
#[doc = "Precedence is: explicit path, TORII_CONFIG, a walk upward from the"]
#[doc = "current directory, then the user configuration directory."]
pub fn discover_config(
    explicit: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, ConfigDiscoveryError> {
    let current = std::env::current_dir()
        .map_err(|source| ConfigDiscoveryError::CurrentDirectory { source })?;
    let environment = std::env::var_os(CONFIG_ENV);
    let global = global_config_path();
    discover_config_from(
        explicit,
        environment.as_deref(),
        &current,
        global.as_deref(),
    )
}

#[doc = "Deterministic configuration discovery used by tests and the CLI."]
pub fn discover_config_from(
    explicit: Option<&std::path::Path>,
    environment: Option<&std::ffi::OsStr>,
    current: &std::path::Path,
    global: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, ConfigDiscoveryError> {
    if let Some(path) = explicit {
        let path = expand_tilde(path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(ConfigDiscoveryError::ExplicitMissing { path });
    }

    if let Some(value) = environment.filter(|value| !value.is_empty()) {
        let path = expand_tilde(std::path::Path::new(value));
        if path.is_file() {
            return Ok(path);
        }
        return Err(ConfigDiscoveryError::EnvironmentMissing { path });
    }

    let mut searched = Vec::new();

    for directory in current.ancestors() {
        let candidate = directory.join(PROJECT_CONFIG_RELATIVE);
        searched.push(candidate.clone());
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    if let Some(path) = global {
        searched.push(path.to_path_buf());
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
    }

    Err(ConfigDiscoveryError::NotFound { searched })
}

const DEFAULT_CONFIG_TEMPLATE: &str = include_str!("../../config/toriimcp/torii.toml.example");

#[doc = "Create a default configuration file at the given path when none exists."]
pub fn bootstrap_default_config_at(path: &std::path::Path) -> Result<bool, std::io::Error> {
    if path.exists() {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
        }
        let auth = parent.join("auth");
        let state = parent.join("state");
        std::fs::create_dir_all(&auth)?;
        std::fs::create_dir_all(&state)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&auth, std::fs::Permissions::from_mode(0o700))?;
            std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    crate::auth::store::atomic_write(path, DEFAULT_CONFIG_TEMPLATE.as_bytes(), 0o600)?;
    Ok(true)
}

#[doc = "Create a default configuration file at the global XDG path when none exists."]
pub fn bootstrap_default_config() -> Result<(std::path::PathBuf, bool), std::io::Error> {
    let Some(path) = global_config_path() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no global config path available",
        ));
    };
    let created = bootstrap_default_config_at(&path)?;
    Ok((path, created))
}

#[doc = "Return the per-user configuration file location when it is known."]
pub fn global_config_path() -> Option<std::path::PathBuf> {
    if let Some(value) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return Some(
            std::path::PathBuf::from(value)
                .join(GLOBAL_CONFIG_DIR)
                .join(CONFIG_FILE_NAME),
        );
    }

    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(|home| {
            std::path::PathBuf::from(home)
                .join(".config")
                .join(GLOBAL_CONFIG_DIR)
                .join(CONFIG_FILE_NAME)
        })
}

#[doc = "Expand a leading tilde in a path using the HOME environment variable."]
pub fn expand_tilde(path: &std::path::Path) -> std::path::PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };

    let Some(rest) = text.strip_prefix('~') else {
        return path.to_path_buf();
    };

    if !rest.is_empty() && !rest.starts_with('/') && !rest.starts_with('\\') {
        return path.to_path_buf();
    }

    let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) else {
        return path.to_path_buf();
    };

    let rest = rest.trim_start_matches(['/', '\\']);
    if rest.is_empty() {
        std::path::PathBuf::from(home)
    } else {
        std::path::PathBuf::from(home).join(rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::fs;
    use std::path::Path;

    fn write(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent directory");
        }
        fs::write(path, "[torii]\nname = \"test\"\n").expect("write configuration");
    }

    #[test]
    fn explicit_path_wins_over_environment_and_walk_up() {
        let root = tempfile::tempdir().expect("temporary directory");
        let explicit = root.path().join("explicit.toml");
        let environment = root.path().join("environment.toml");
        let project = root.path().join("project");
        let walked = project.join(PROJECT_CONFIG_RELATIVE);
        write(&explicit);
        write(&environment);
        write(&walked);

        let found = discover_config_from(
            Some(&explicit),
            Some(OsStr::new(environment.to_str().expect("utf-8 path"))),
            &project,
            None,
        )
        .expect("discovery succeeds");

        assert_eq!(found, explicit);
    }

    #[test]
    fn environment_wins_over_walk_up() {
        let root = tempfile::tempdir().expect("temporary directory");
        let environment = root.path().join("environment.toml");
        let project = root.path().join("project");
        let walked = project.join(PROJECT_CONFIG_RELATIVE);
        write(&environment);
        write(&walked);

        let found = discover_config_from(
            None,
            Some(OsStr::new(environment.to_str().expect("utf-8 path"))),
            &project,
            None,
        )
        .expect("discovery succeeds");

        assert_eq!(found, environment);
    }

    #[test]
    fn walk_up_finds_project_configuration_from_a_nested_directory() {
        let root = tempfile::tempdir().expect("temporary directory");
        let project = root.path().join("project");
        let nested = project.join("crates/service/src");
        fs::create_dir_all(&nested).expect("create nested directory");
        let expected = project.join(PROJECT_CONFIG_RELATIVE);
        write(&expected);

        let found = discover_config_from(None, None, &nested, None).expect("discovery succeeds");

        assert_eq!(found, expected);
    }

    #[test]
    fn global_path_is_used_when_walk_up_fails() {
        let root = tempfile::tempdir().expect("temporary directory");
        let nested = root.path().join("isolated/deep");
        fs::create_dir_all(&nested).expect("create nested directory");
        let global = root.path().join("global/torii.toml");
        write(&global);

        let found =
            discover_config_from(None, None, &nested, Some(&global)).expect("discovery succeeds");

        assert_eq!(found, global);
    }

    #[test]
    fn missing_explicit_path_is_reported_without_fallthrough() {
        let root = tempfile::tempdir().expect("temporary directory");
        let project = root.path().join("project");
        write(&project.join(PROJECT_CONFIG_RELATIVE));
        let missing = root.path().join("missing.toml");

        let error = discover_config_from(Some(&missing), None, &project, None)
            .expect_err("discovery fails");

        assert!(matches!(
            error,
            ConfigDiscoveryError::ExplicitMissing { .. }
        ));
    }

    #[test]
    fn missing_configuration_lists_every_candidate() {
        let root = tempfile::tempdir().expect("temporary directory");
        let nested = root.path().join("one/two");
        fs::create_dir_all(&nested).expect("create nested directory");

        let error = discover_config_from(None, None, &nested, None).expect_err("discovery fails");

        let text = error.to_string();
        assert!(text.contains("no configuration file found"));
        assert!(text.contains("config/toriimcp/torii.toml"));
        assert!(text.contains(CONFIG_ENV));
    }

    #[test]
    fn bootstrap_default_config_creates_file_and_dirs_without_overwrite() {
        let root = tempfile::tempdir().expect("temporary directory");
        let path = root.path().join("toriimcp").join("torii.toml");

        let created = bootstrap_default_config_at(&path).expect("bootstrap succeeds");
        assert!(created);
        assert!(path.is_file());
        assert!(root.path().join("toriimcp/auth").is_dir());
        assert!(root.path().join("toriimcp/state").is_dir());

        let contents = fs::read_to_string(&path).expect("read config");
        assert!(contents.contains("[torii]"));

        fs::write(&path, "custom = true\n").expect("overwrite");
        let created_again = bootstrap_default_config_at(&path).expect("bootstrap succeeds");
        assert!(!created_again);
        let contents_after = fs::read_to_string(&path).expect("read config");
        assert_eq!(contents_after, "custom = true\n");
    }
}
