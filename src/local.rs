//! What this machine remembers about a project's Hall. Kept in the user's config folder,
//! never in the project, so that a SafeConduct can't be committed by accident.
use anyhow::{Context, Result};
use data_encoding::{BASE32_NOPAD, HEXLOWER};
use iroh::{EndpointAddr, EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pass {
    pub hall: EndpointAddr,
    pub safe_conduct: String,
}

/// The project in the current folder. All checkouts with the same git remote share a Hall.
pub struct Project {
    pub folder: String,
    pub branch: Option<String>,
    dir: PathBuf,
}

impl Project {
    pub fn current() -> Result<Self> {
        let root = match git(&["rev-parse", "--show-toplevel"]) {
            Some(root) => PathBuf::from(root),
            None => env::current_dir()?,
        };
        let identity = git(&["remote", "get-url", "origin"])
            .map_or_else(|| root.to_string_lossy().into_owned(), |remote| normalize_remote(&remote));
        let home = match env::var_os("HERALDS_HOME") {
            Some(home) => PathBuf::from(home),
            None => dirs::config_dir().context("This system has no config folder. Set HERALDS_HOME.")?.join("heralds"),
        };
        Ok(Self {
            folder: root.file_name().map_or_else(|| "home".into(), |name| name.to_string_lossy().into_owned()),
            branch: git(&["branch", "--show-current"]),
            dir: home.join(slug(&identity)),
        })
    }

    /// Where the Sovereign's machine keeps the Hall itself.
    pub fn hall(&self) -> HallDir {
        HallDir(self.dir.join("hall"))
    }

    pub fn pass(&self) -> Result<Option<Pass>> {
        let Some(mut pass) = read_json::<Pass>(&self.dir.join("pass.json"))? else {
            return Ok(None);
        };
        // The Hall's own machine knows its current address, so it needs no lookup.
        if let Some(address) = self.hall().address()? {
            pass.hall = address;
        }
        Ok(Some(pass))
    }

    pub fn save_pass(&self, pass: &Pass) -> Result<()> {
        write_private(&self.dir.join("pass.json"), &serde_json::to_vec(pass)?)
    }

    /// Deletes the Hall and this machine's SafeConduct.
    pub fn forget(&self) -> Result<()> {
        fs::remove_dir_all(&self.dir).with_context(|| format!("Couldn't delete {}", self.dir.display()))
    }
}

pub struct HallDir(pub PathBuf);

impl HallDir {
    pub fn database(&self) -> PathBuf {
        self.0.join("chronicle.db")
    }

    pub fn exists(&self) -> bool {
        self.database().exists()
    }

    pub fn create(&self) -> Result<()> {
        create_private_dir(&self.0)
    }

    pub fn log(&self) -> Result<fs::File> {
        Ok(fs::File::create(self.0.join("hall.log"))?)
    }

    /// Held by the running Hall, so that it can't be opened twice.
    pub fn lock(&self) -> Result<fs::File> {
        let file = fs::OpenOptions::new().write(true).create(true).truncate(false).open(self.0.join("lock"))?;
        file.try_lock().ok().context("This Hall is already open.")?;
        Ok(file)
    }

    /// The same key means the same address, so a Summons survives a restart.
    pub fn key(&self) -> Result<SecretKey> {
        let file = self.0.join("key");
        if file.exists() {
            let bytes: [u8; 32] = fs::read(&file)?.as_slice().try_into().context("The Hall's key file is damaged.")?;
            return Ok(SecretKey::from_bytes(&bytes));
        }
        let key = SecretKey::generate();
        write_private(&file, &key.to_bytes())?;
        Ok(key)
    }

    pub fn address(&self) -> Result<Option<EndpointAddr>> {
        read_json(&self.0.join("address.json"))
    }

    pub fn save_address(&self, address: &EndpointAddr) -> Result<()> {
        write_private(&self.0.join("address.json"), &serde_json::to_vec(address)?)
    }
}

/// A Summons names the Hall and carries a one-time secret.
pub fn write_summons(hall: EndpointId, secret: &str) -> Result<String> {
    let secret = HEXLOWER.decode(secret.as_bytes())?;
    let code = BASE32_NOPAD.encode(&[hall.as_bytes().as_slice(), &secret].concat());
    Ok(format!("summons-{}", code.to_lowercase()))
}

pub fn read_summons(summons: &str) -> Result<(EndpointId, String)> {
    let parse = || {
        let code = summons.trim().strip_prefix("summons-")?.to_uppercase();
        let bytes = BASE32_NOPAD.decode(code.as_bytes()).ok()?;
        let (hall, secret) = bytes.split_at_checked(32)?;
        let hall = EndpointId::from_bytes(hall.try_into().ok()?).ok()?;
        (secret.len() == 32).then(|| (hall, HEXLOWER.encode(secret)))
    };
    parse().context("That isn't a complete Summons. It starts with \"summons-\".")
}

fn git(arguments: &[&str]) -> Option<String> {
    let output = Command::new("git").args(arguments).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// `git@github.com:Owner/Repo.git` and `https://token@github.com/owner/repo` are the same project.
fn normalize_remote(remote: &str) -> String {
    let remote = remote.split_once("://").map_or_else(|| remote.replacen(':', "/", 1), |(_, rest)| rest.into());
    let (host, path) = remote.split_once('/').unwrap_or((&remote, ""));
    let host = host.rsplit('@').next().unwrap_or(host);
    let path = path.trim_matches('/').trim_end_matches(".git");
    format!("{host}/{path}").to_lowercase()
}

/// A readable folder name, with a hash so that different projects never collide.
fn slug(identity: &str) -> String {
    let readable: String = identity.chars().map(|letter| if letter.is_ascii_alphanumeric() { letter } else { '-' }).collect();
    let tail = &readable[readable.len().saturating_sub(60)..];
    format!("{}-{}", tail.trim_matches('-'), &HEXLOWER.encode(&Sha256::digest(identity))[..8])
}

fn read_json<T: for<'a> Deserialize<'a>>(file: &Path) -> Result<Option<T>> {
    if !file.exists() {
        return Ok(None);
    }
    let value = serde_json::from_slice(&fs::read(file)?).with_context(|| format!("{} is damaged.", file.display()))?;
    Ok(Some(value))
}

fn create_private_dir(dir: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir).with_context(|| format!("Couldn't create {}", dir.display()))
}

/// Writes a file only this user can read, replacing the old one in a single step.
fn write_private(file: &Path, bytes: &[u8]) -> Result<()> {
    create_private_dir(file.parent().context("The file needs a folder.")?)?;
    let draft = file.with_extension("new");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut open = options.open(&draft)?;
    open.write_all(bytes)?;
    open.sync_all()?;
    fs::rename(&draft, file).with_context(|| format!("Couldn't write {}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_project_for_every_kind_of_remote() {
        for remote in [
            "https://github.com/Illuminum2/BrutalVanilla.git",
            "https://user:token@github.com/illuminum2/brutalvanilla",
            "git@github.com:Illuminum2/BrutalVanilla.git",
            "ssh://git@github.com/Illuminum2/BrutalVanilla.git/",
        ] {
            assert_eq!(normalize_remote(remote.trim_end_matches('/')), "github.com/illuminum2/brutalvanilla", "{remote}");
        }
        assert_ne!(slug("a/b-c"), slug("a-b/c"));
        assert!(slug("/home/jörg/ä/プロジェクト").is_ascii());
    }

    #[test]
    fn summons_survives_copying_and_rejects_damage() {
        let hall = SecretKey::generate().public();
        let secret = "ab".repeat(32);
        let summons = write_summons(hall, &secret).unwrap();
        assert_eq!(read_summons(&format!(" {summons}\n")).unwrap(), (hall, secret));
        assert!(read_summons(&summons[..summons.len() - 4]).is_err());
        assert!(read_summons("summons-").is_err());
    }
}
