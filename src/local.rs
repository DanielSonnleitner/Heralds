//! What this machine remembers about a project's Hall. Kept in the user's config folder,
//! never in the project, so that a SafeConduct can't be committed by accident.
use crate::protocol::Missive;
use anyhow::{Context, Result};
use data_encoding::{BASE32_NOPAD, HEXLOWER};
use iroh::{EndpointAddr, EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{Read, Write},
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
    pub inbox: Inbox,
    dir: PathBuf,
}

impl Project {
    pub fn current() -> Result<Self> {
        let root = root()?;
        let identity = git(&["remote", "get-url", "origin"])
            .map_or_else(|| root.to_string_lossy().into_owned(), |remote| normalize_remote(&remote));
        Ok(Self {
            folder: root.file_name().map_or_else(|| "home".into(), |name| name.to_string_lossy().into_owned()),
            branch: git(&["branch", "--show-current"]),
            inbox: Inbox::of(&root)?,
            dir: home()?.join(slug(&identity)),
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
        } else if let Ok(Some(relay)) = read_json::<EndpointAddr>(&self.dir.join("relay.json"))
            && relay.id == pass.hall.id
        {
            pass.hall = relay;
        }
        Ok(Some(pass))
    }

    pub fn save_pass(&self, pass: &Pass) -> Result<()> {
        write_private(&self.dir.join("pass.json"), &serde_json::to_vec(pass)?)
    }

    /// Saves looking the Hall up on the internet for every request, which is slow and sometimes fails.
    pub fn remember_relay(&self, relay: &EndpointAddr) {
        // Only a shortcut, so failing to save it doesn't matter.
        let _ = serde_json::to_vec(relay).map(|json| write_private(&self.dir.join("relay.json"), &json));
    }

    /// Deletes the Hall and this machine's SafeConduct.
    pub fn forget(&self) -> Result<()> {
        fs::remove_dir_all(&self.dir).with_context(|| format!("Couldn't delete {}", self.dir.display()))
    }
}

/// Missives that wait on this machine until the agent in this folder is next active.
/// Hooks run after every step the agent takes, so this uses neither the network nor git.
pub struct Inbox(PathBuf);

impl Inbox {
    pub fn current() -> Result<Self> {
        Self::of(&root()?)
    }

    fn of(root: &Path) -> Result<Self> {
        Ok(Self(home()?.join("inboxes").join(slug(&root.to_string_lossy()))))
    }

    #[cfg(test)]
    pub fn at(folder: &Path) -> Self {
        Self(folder.to_owned())
    }

    /// Held by the one session per folder that listens, so that a Missive isn't handled twice.
    pub fn lock(&self) -> Result<fs::File> {
        create_private_dir(&self.0)?;
        let file = fs::OpenOptions::new().write(true).create(true).truncate(false).open(self.0.join("lock"))?;
        file.try_lock().ok().context("Another session in this folder is already listening.")?;
        Ok(file)
    }

    pub fn keep(&self, missive: &Missive) -> Result<()> {
        let mut options = fs::OpenOptions::new();
        // Windows only locks files that are open for reading or full writing.
        options.read(true).append(true).create(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(self.missives())?;
        file.lock()?;
        let mut line = serde_json::to_vec(missive)?;
        line.push(b'\n');
        file.write_all(&line)?;
        Ok(())
    }

    /// Hands over everything that waits, once.
    pub fn take(&self) -> Result<Vec<Missive>> {
        let Ok(mut file) = fs::OpenOptions::new().read(true).write(true).open(self.missives()) else {
            return Ok(Vec::new());
        };
        file.lock()?;
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        file.set_len(0)?;
        Ok(text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect())
    }

    /// Notes that the human typed something. The listener passes it on to the Hall.
    pub fn note_human(&self) {
        // Without this folder nothing has ever listened here, so nobody needs to know.
        let _ = fs::write(self.0.join("human"), "");
    }

    pub fn human_was_here(&self) -> bool {
        fs::remove_file(self.0.join("human")).is_ok()
    }

    fn missives(&self) -> PathBuf {
        self.0.join("missives.jsonl")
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

fn home() -> Result<PathBuf> {
    match env::var_os("HERALDS_HOME") {
        Some(home) => Ok(PathBuf::from(home)),
        None => Ok(dirs::config_dir().context("This system has no config folder. Set HERALDS_HOME.")?.join("heralds")),
    }
}

/// The checkout around the current folder, or the current folder itself outside of git.
fn root() -> Result<PathBuf> {
    let current = env::current_dir()?;
    Ok(current.ancestors().find(|folder| folder.join(".git").exists()).unwrap_or(&current).to_owned())
}

/// Agent hosts name the project's folder, because the agent itself may have moved elsewhere.
pub fn enter_project_folder() {
    if let Some(folder) = env::var_os("CLAUDE_PROJECT_DIR") {
        let _ = env::set_current_dir(folder);
    }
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
    fn inbox_hands_over_each_missive_once() {
        let dir = tempfile::TempDir::new().unwrap();
        let inbox = Inbox::at(&dir.path().join("inbox"));
        assert!(inbox.take().unwrap().is_empty());
        inbox.note_human();
        assert!(!inbox.human_was_here(), "nobody listens here yet");

        let lock = inbox.lock().unwrap();
        assert!(inbox.lock().is_err());
        drop(lock);
        assert!(inbox.lock().is_ok());

        for id in 1..=2 {
            inbox.keep(&Missive { id, body: "two\nlines".into(), ..Missive::default() }).unwrap();
        }
        assert_eq!(inbox.take().unwrap().iter().map(|missive| missive.id).collect::<Vec<_>>(), [1, 2]);
        assert!(inbox.take().unwrap().is_empty());
        inbox.keep(&Missive { id: 3, ..Missive::default() }).unwrap();
        assert_eq!(inbox.take().unwrap().len(), 1);

        inbox.note_human();
        assert!(inbox.human_was_here());
        assert!(!inbox.human_was_here());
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
