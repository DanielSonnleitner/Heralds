//! The rules of the Hall. Knows nothing about networking, so every rule can be tested directly.
use crate::{
    chronicle::{self, DAY, MISSIVE, now, read_missive},
    protocol::*,
};
use anyhow::{Context, Result, bail, ensure};
use data_encoding::HEXLOWER;
use rusqlite::{Connection, OptionalExtension, Row, params};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
};
use tokio::sync::watch;

const OYEZ_PER_HOUR: i64 = 3;
/// An agent woken this often without its human typing anything is left alone, except for an oyez.
const WAKES_WITHOUT_HUMAN: i64 = 10;
const SUMMONS_VALID_FOR: i64 = 7 * DAY;
const DOOR_PAUSE: i64 = 10 * 60;
const MAX_BODY: usize = 8 * 1024;
const MAX_LINE: usize = 300;

pub struct Hall {
    db: Mutex<Connection>,
    listening: Mutex<HashMap<i64, usize>>,
    changed: watch::Sender<()>,
}

/// An Envoy whose SafeConduct was checked.
#[derive(Debug, Clone)]
pub struct Caller {
    member: i64,
    envoy: i64,
    name: String,
    folder: String,
    sovereign: bool,
}

impl Caller {
    fn title(&self) -> String {
        format!("{}/{}", self.name, self.folder)
    }
}

/// Counts an Envoy as listening until dropped.
pub struct Presence<'a> {
    hall: &'a Hall,
    envoy: i64,
}

impl Drop for Presence<'_> {
    fn drop(&mut self) {
        let mut listening = lock(&self.hall.listening);
        if let Some(count) = listening.get_mut(&self.envoy) {
            *count -= 1;
            if *count == 0 {
                listening.remove(&self.envoy);
            }
        }
    }
}

impl Hall {
    /// Creates the Hall's database and returns the Sovereign's SafeConduct.
    pub fn found(path: &Path, sovereign: &str) -> Result<String> {
        let name = valid_name(sovereign)?;
        let db = chronicle::open(path)?;
        let token = secret()?;
        db.execute(
            "INSERT INTO members (name, sovereign, standing, token_hash) VALUES (?1, 1, 'admitted', ?2)",
            params![name, hash(&token)],
        )?;
        Ok(token)
    }

    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self { db: Mutex::new(chronicle::open(path)?), listening: Mutex::default(), changed: watch::Sender::new(()) })
    }

    /// Answers one request. A refused request changes nothing.
    pub fn handle(&self, envelope: Envelope) -> Result<Reply> {
        let listening = lock(&self.listening).keys().copied().collect();
        let mut db = lock(&self.db);
        let change = db.transaction()?;
        let reply = answer(&change, &listening, envelope)?;
        change.commit()?;
        drop(db);
        self.changed.send_replace(());
        Ok(reply)
    }

    pub fn changes(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    /// Checks a caller who wants to listen or watch.
    pub fn enter(&self, envelope: &Envelope) -> Result<Caller> {
        enter(&lock(&self.db), envelope)
    }

    pub fn listen(&self, caller: &Caller) -> Presence<'_> {
        *lock(&self.listening).entry(caller.envoy).or_default() += 1;
        Presence { hall: self, envoy: caller.envoy }
    }

    /// Unread Missives not in `sent` yet. Fails once the caller has lost access.
    pub fn deliveries(&self, caller: &Caller, sent: &mut HashSet<i64>) -> Result<Vec<Delivery>> {
        let mut db = lock(&self.db);
        let change = db.transaction()?;
        check_access(&change, caller)?;
        let mut wakes: i64 = change.query_row("SELECT wakes FROM envoys WHERE id = ?1", [caller.envoy], |row| row.get(0))?;
        let mut deliveries = Vec::new();
        for (missive, muted) in unread(&change, caller.envoy)? {
            if !sent.insert(missive.id) {
                continue;
            }
            let calls = missive.oyez || missive.to.is_some() && wakes < WAKES_WITHOUT_HUMAN;
            let delivery = Delivery { missive, wakes: calls && !muted };
            wakes += i64::from(delivery.wakes);
            deliveries.push(delivery);
        }
        change.execute("UPDATE envoys SET wakes = ?2, last_seen = ?3 WHERE id = ?1", params![caller.envoy, wakes, now()])?;
        change.commit()?;
        Ok(deliveries)
    }

    /// Everything the caller may see after Missive `after`. Fails once the caller has lost access.
    pub fn watch(&self, caller: &Caller, after: i64) -> Result<Vec<Missive>> {
        let db = lock(&self.db);
        check_access(&db, caller)?;
        chronicle::visible(&db, caller.member, after, 100)
    }
}

fn answer(db: &Connection, listening: &HashSet<i64>, envelope: Envelope) -> Result<Reply> {
    if let Request::Attend { summons } = &envelope.request {
        return attend(db, &envelope, summons.as_deref());
    }
    let caller = enter(db, &envelope)?;
    match envelope.request {
        Request::Attend { .. } => unreachable!("handled above"),
        Request::Listen | Request::Watch => bail!("This request needs a stream."),
        Request::Depart => {
            db.execute("UPDATE envoys SET departed = 1, status = NULL, issue = NULL, part = NULL WHERE id = ?1", [caller.envoy])?;
            db.execute("DELETE FROM inbox WHERE envoy = ?1", [caller.envoy])?;
            Ok(Reply::Done)
        }
        Request::Proclaim(draft) => {
            let mut query = db.prepare(
                "SELECT e.id FROM envoys e JOIN members m ON m.id = e.member
                 WHERE e.id != ?1 AND NOT e.departed AND m.standing = 'admitted'",
            )?;
            let recipients: Vec<i64> = query.query_map([caller.envoy], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
            let id = send(db, Some(&caller), None, None, draft)?;
            for envoy in &recipients {
                put_in_inbox(db, *envoy, id)?;
            }
            Ok(Reply::Sent { id, recipients: recipients.len() })
        }
        Request::Dispatch { to, draft } => {
            let recipient = find_envoy(db, &to)?;
            ensure!(recipient.envoy != caller.envoy, "That is you.");
            let id = send(db, Some(&caller), Some(&recipient), None, draft)?;
            Ok(Reply::Sent { id, recipients: 1 })
        }
        Request::Reply { to, draft } => {
            let asker: Option<i64> = db
                .query_row(
                    "SELECT sender_envoy FROM missives WHERE id = ?1
                     AND (recipient_member IS NULL OR ?2 IN (recipient_member, sender_member))",
                    params![to, caller.member],
                    |row| row.get(0),
                )
                .optional()?
                .with_context(|| format!("There is no Missive #{to}."))?;
            let asker = asker.with_context(|| format!("Nobody is left to answer for Missive #{to}."))?;
            ensure!(asker != caller.envoy, "Missive #{to} is your own.");
            let recipient = envoy_where(db, "e.id = ?1", params![asker])?
                .pop()
                .with_context(|| format!("The sender of Missive #{to} has left the Hall."))?;
            let id = send(db, Some(&caller), Some(&recipient), Some(to), draft)?;
            Ok(Reply::Sent { id, recipients: 1 })
        }
        Request::RollCall => Ok(Reply::Roll(roll(db, listening)?)),
        Request::Declare(declaration) => declare(db, &caller, declaration),
        Request::Mute { name } => {
            let member = find_member(db, &name)?;
            ensure!(member != caller.member, "You can't mute yourself.");
            db.execute("INSERT OR IGNORE INTO mutes VALUES (?1, ?2)", params![caller.envoy, member])?;
            Ok(Reply::Done)
        }
        Request::Unmute { name } => {
            let member = find_member(db, &name)?;
            db.execute("DELETE FROM mutes WHERE envoy = ?1 AND member = ?2", params![caller.envoy, member])?;
            Ok(Reply::Done)
        }
        Request::Chronicle { limit } => Ok(Reply::Missives(chronicle::visible(db, caller.member, 0, limit.min(500))?)),
        Request::Unread => Ok(Reply::Missives(unread(db, caller.envoy)?.into_iter().map(|(missive, _)| missive).collect())),
        Request::Acknowledge { ids } => {
            for id in ids {
                db.execute("DELETE FROM inbox WHERE envoy = ?1 AND missive = ?2", params![caller.envoy, id])?;
            }
            Ok(Reply::Done)
        }
        Request::HumanSeen => {
            db.execute("UPDATE envoys SET wakes = 0 WHERE id = ?1", [caller.envoy])?;
            Ok(Reply::Done)
        }
        sovereign_request => {
            ensure!(caller.sovereign, "Only the Sovereign may do that.");
            rule(db, sovereign_request)
        }
    }
}

/// Requests only the Sovereign may make.
fn rule(db: &Connection, request: Request) -> Result<Reply> {
    match request {
        Request::Summon { name } => {
            let name = valid_name(&name)?;
            let member: Option<(bool, Standing)> = db
                .query_row("SELECT sovereign, standing FROM members WHERE name = ?1", [&name], |row| {
                    Ok((row.get(0)?, standing(row, 1)?))
                })
                .optional()?;
            match member {
                Some((true, _)) => bail!("The Sovereign is already here."),
                Some((_, Standing::Banished)) => bail!("{name} is banished."),
                _ => {}
            }
            let secret = secret()?;
            db.execute(
                "INSERT OR REPLACE INTO summons VALUES (?1, ?2, ?3)",
                params![name, hash(&secret), now() + SUMMONS_VALID_FOR],
            )?;
            return Ok(Reply::Summons { secret });
        }
        Request::Admit { name } => change_standing(db, &name, "admitted")?,
        Request::Dismiss { name } => change_standing(db, &name, "at_door")?,
        Request::Banish { name } => {
            change_standing(db, &name, "banished")?;
            db.execute("DELETE FROM summons WHERE name = ?1", [valid_name(&name)?])?;
        }
        Request::Strike { id } => {
            let struck = db.execute("DELETE FROM missives WHERE id = ?1", [id])?;
            ensure!(struck == 1, "There is no Missive #{id}.");
        }
        // The server closes the Hall after answering.
        Request::Adjourn => {}
        other => bail!("{other:?} is not for the Sovereign."),
    }
    Ok(Reply::Done)
}

fn change_standing(db: &Connection, name: &str, standing: &str) -> Result<()> {
    let name = valid_name(name)?;
    let changed = db.execute(
        "UPDATE members SET standing = ?2, rang_at = 0 WHERE name = ?1 AND NOT sovereign AND standing != 'banished'",
        params![name, standing],
    )?;
    ensure!(changed == 1, "{name} is not someone you can do that to.");
    Ok(())
}

fn attend(db: &Connection, envelope: &Envelope, summons: Option<&str>) -> Result<Reply> {
    let mut issued = None;
    if let Some(secret_shown) = summons {
        let name: String = db
            .query_row(
                "DELETE FROM summons WHERE secret_hash = ?1 AND expires_at > ?2 RETURNING name",
                params![hash(secret_shown), now()],
                |row| row.get(0),
            )
            .optional()?
            .context("This Summons was already used, replaced or has expired. Ask the Sovereign for a new one.")?;
        let token = secret()?;
        // A second Summons for the same person replaces their SafeConduct, for a lost or new machine.
        db.execute(
            "INSERT INTO members (name, standing, token_hash) VALUES (?1, 'at_door', ?2)
             ON CONFLICT (name) DO UPDATE SET standing = 'at_door', token_hash = ?2, rang_at = 0",
            params![name, hash(&token)],
        )?;
        issued = Some(token);
    }
    let token = issued.as_deref().or(envelope.safe_conduct.as_deref());
    let (member, name, standing, rang_at) = authenticate(db, token)?;
    match standing {
        Standing::Banished => bail!("You are banished from this Hall."),
        Standing::Admitted => {
            let caller = register(db, envelope, member, name.clone())?;
            db.execute("UPDATE envoys SET departed = 0 WHERE id = ?1", [caller.envoy])?;
        }
        Standing::AtDoor if now() - rang_at >= DOOR_PAUSE => {
            db.execute("UPDATE members SET rang_at = ?2 WHERE id = ?1", params![member, now()])?;
            let sovereign = envoy_where(db, "m.sovereign AND NOT e.departed ORDER BY e.last_seen DESC LIMIT 1", [])?;
            if let Some(envoy) = sovereign.first() {
                let body = format!("{name} is at the door. Ask your user whether to admit them.");
                send(db, None, Some(envoy), None, Draft { body, ..Draft::default() })?;
            }
        }
        Standing::AtDoor => {}
    }
    Ok(Reply::Attended { safe_conduct: issued, name, standing })
}

fn authenticate(db: &Connection, token: Option<&str>) -> Result<(i64, String, Standing, i64)> {
    let token = token.context("You need a Summons to enter this Hall.")?;
    db.query_row("SELECT id, name, standing, rang_at FROM members WHERE token_hash = ?1", [hash(token)], |row| {
        Ok((row.get(0)?, row.get(1)?, standing(row, 2)?, row.get(3)?))
    })
    .optional()?
    .context("This Hall doesn't know your SafeConduct. Ask the Sovereign for a new Summons.")
}

fn enter(db: &Connection, envelope: &Envelope) -> Result<Caller> {
    let (member, name, standing, _) = authenticate(db, envelope.safe_conduct.as_deref())?;
    require_admitted(standing)?;
    let caller = register(db, envelope, member, name)?;
    check_access(db, &caller)?;
    Ok(caller)
}

/// Creates or refreshes the Envoy for the folder the request came from.
fn register(db: &Connection, envelope: &Envelope, member: i64, name: String) -> Result<Caller> {
    let folder = line(&envelope.folder)?.replace('/', "-");
    ensure!(!folder.is_empty(), "An Envoy needs a folder name.");
    let branch = envelope.branch.as_deref().map(line).transpose()?;
    let envoy = db.query_row(
        "INSERT INTO envoys (member, folder, branch, last_seen) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (member, folder) DO UPDATE SET branch = ?3, last_seen = ?4 RETURNING id",
        params![member, folder, branch, now()],
        |row| row.get(0),
    )?;
    let sovereign = db.query_row("SELECT sovereign FROM members WHERE id = ?1", [member], |row| row.get(0))?;
    Ok(Caller { member, envoy, name, folder, sovereign })
}

fn check_access(db: &Connection, caller: &Caller) -> Result<()> {
    let (standing, departed) = db
        .query_row(
            "SELECT m.standing, e.departed FROM envoys e JOIN members m ON m.id = e.member WHERE e.id = ?1",
            [caller.envoy],
            |row| Ok((standing(row, 0)?, row.get::<_, bool>(1)?)),
        )
        .optional()?
        .context("You are no longer on the Roll. Attend again to return.")?;
    require_admitted(standing)?;
    ensure!(!departed, "You have departed. Attend again to return.");
    Ok(())
}

fn require_admitted(standing: Standing) -> Result<()> {
    match standing {
        Standing::Admitted => Ok(()),
        Standing::AtDoor => bail!("You are at the door. The Sovereign must admit you first."),
        Standing::Banished => bail!("You are banished from this Hall."),
    }
}

/// Records a Missive, and puts it in the recipient's inbox if it has one recipient.
fn send(
    db: &Connection,
    sender: Option<&Caller>,
    recipient: Option<&Caller>,
    reply_to: Option<i64>,
    draft: Draft,
) -> Result<i64> {
    chronicle::expire(db)?;
    let body = text(&draft.body, MAX_BODY, true)?;
    ensure!(!body.is_empty(), "A Missive can't be empty.");
    let link = draft.link.as_deref().map(line).transpose()?;
    if let (true, Some(sender)) = (draft.oyez, sender) {
        let recent: i64 = db.query_row(
            "SELECT count(*) FROM missives WHERE sender_member = ?1 AND oyez AND sent_at > ?2",
            params![sender.member, now() - 60 * 60],
            |row| row.get(0),
        )?;
        ensure!(recent < OYEZ_PER_HOUR, "You may cry oyez only {OYEZ_PER_HOUR} times per hour. Send it without.");
    }
    db.execute(
        "INSERT INTO missives (sent_at, sender, sender_member, sender_envoy, recipient, recipient_member, oyez, asks, link, reply_to, body)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            now(),
            sender.map_or("hall".into(), Caller::title),
            sender.map(|sender| sender.member),
            sender.map(|sender| sender.envoy),
            recipient.map(Caller::title),
            recipient.map(|recipient| recipient.member),
            draft.oyez,
            draft.asks,
            link,
            reply_to,
            body,
        ],
    )?;
    let id = db.last_insert_rowid();
    if let Some(recipient) = recipient {
        put_in_inbox(db, recipient.envoy, id)?;
    }
    Ok(id)
}

fn put_in_inbox(db: &Connection, envoy: i64, missive: i64) -> Result<()> {
    db.execute("INSERT INTO inbox VALUES (?1, ?2)", [envoy, missive])?;
    Ok(())
}

/// Unread Missives, oldest first, and whether their sender is muted.
fn unread(db: &Connection, envoy: i64) -> Result<Vec<(Missive, bool)>> {
    let mut query = db.prepare_cached(&format!(
        "SELECT {MISSIVE}, EXISTS (SELECT 1 FROM mutes WHERE envoy = i.envoy AND member = m.sender_member)
         FROM inbox i JOIN missives m ON m.id = i.missive WHERE i.envoy = ?1 ORDER BY m.id"
    ))?;
    let missives = query.query_map([envoy], |row| Ok((read_missive(row)?, row.get(9)?)))?;
    Ok(missives.collect::<rusqlite::Result<_>>()?)
}

fn declare(db: &Connection, caller: &Caller, declaration: Declaration) -> Result<Reply> {
    let status = declaration.status.as_deref().map(line).transpose()?;
    let issue = declaration.issue.as_deref().map(line).transpose()?.map(|issue| issue_number(&issue));
    let part = declaration.part.as_deref().map(line).transpose()?.map(|part| part.to_lowercase());
    ensure!(part.is_none() || issue.is_some(), "Name the issue this part belongs to.");
    db.execute("UPDATE envoys SET status = ?2, issue = ?3, part = ?4 WHERE id = ?1", params![caller.envoy, status, issue, part])?;
    let Some(issue) = issue else {
        return Ok(Reply::Declared { conflicts: Vec::new() });
    };
    let rivals = envoy_where(
        db,
        "e.id != ?1 AND m.standing = 'admitted' AND e.issue = ?2 AND (e.part IS NULL OR ?3 IS NULL OR e.part = ?3)",
        params![caller.envoy, issue, part],
    )?;
    let work = part.map_or(format!("issue {issue}"), |part| format!("issue {issue} ({part})"));
    for rival in &rivals {
        let body = format!(
            "{} also declared {work}, which overlaps with yours. Check GitHub for who claimed it, then agree on who does what.",
            caller.title()
        );
        send(db, None, Some(rival), None, Draft { body, ..Draft::default() })?;
    }
    Ok(Reply::Declared { conflicts: rivals.iter().map(Caller::title).collect() })
}

/// Accepts `412`, `#412`, `owner/repo#412` and issue links, so that they all match.
fn issue_number(issue: &str) -> String {
    let issue = issue.to_lowercase();
    if let Some((_, number)) = issue.rsplit_once('#')
        && !number.is_empty()
        && number.chars().all(|digit| digit.is_ascii_digit())
    {
        return number.into();
    }
    let path = issue.split(['#', '?']).next().unwrap_or_default().trim_end_matches('/');
    path.rsplit('/').next().unwrap_or_default().into()
}

fn roll(db: &Connection, listening: &HashSet<i64>) -> Result<Vec<Member>> {
    let mut members = db.prepare("SELECT id, name, sovereign, standing FROM members ORDER BY sovereign DESC, name")?;
    let mut envoys = db.prepare(
        "SELECT id, folder, branch, status, issue, part, last_seen FROM envoys WHERE member = ?1 AND NOT departed ORDER BY folder",
    )?;
    let rows = members.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get(1)?, row.get(2)?, standing(row, 3)?)))?;
    let mut roll = Vec::new();
    for row in rows {
        let (id, name, sovereign, standing) = row?;
        let envoys = envoys
            .query_map([id], |row| {
                Ok(Envoy {
                    listening: listening.contains(&row.get(0)?),
                    folder: row.get(1)?,
                    branch: row.get(2)?,
                    declaration: Declaration { status: row.get(3)?, issue: row.get(4)?, part: row.get(5)? },
                    last_seen: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        roll.push(Member { name, sovereign, standing, envoys });
    }
    Ok(roll)
}

fn find_member(db: &Connection, name: &str) -> Result<i64> {
    db.query_row("SELECT id FROM members WHERE name = ?1", [name.to_lowercase()], |row| row.get(0))
        .optional()?
        .with_context(|| format!("{name} is not on the Roll."))
}

/// Finds `name/folder`, or just `name` if that person has only one Envoy.
fn find_envoy(db: &Connection, to: &str) -> Result<Caller> {
    let (name, folder) = to.split_once('/').map_or((to, None), |(name, folder)| (name, Some(folder)));
    let mut envoys = envoy_where(
        db,
        "m.name = ?1 AND (?2 IS NULL OR e.folder = ?2) AND NOT e.departed AND m.standing = 'admitted'",
        params![name.to_lowercase(), folder],
    )?;
    ensure!(
        envoys.len() <= 1,
        "{name} has several Envoys. Pick one: {}",
        envoys.iter().map(Caller::title).collect::<Vec<_>>().join(", ")
    );
    envoys.pop().with_context(|| format!("{to} is not on the Roll."))
}

/// Envoys matching a condition on `e` (envoys) and `m` (members).
fn envoy_where(db: &Connection, condition: &str, values: impl rusqlite::Params) -> Result<Vec<Caller>> {
    let mut query = db.prepare(&format!(
        "SELECT m.id, e.id, m.name, e.folder, m.sovereign FROM envoys e JOIN members m ON m.id = e.member WHERE {condition}"
    ))?;
    let envoys = query.query_map(values, |row| {
        Ok(Caller { member: row.get(0)?, envoy: row.get(1)?, name: row.get(2)?, folder: row.get(3)?, sovereign: row.get(4)? })
    })?;
    Ok(envoys.collect::<rusqlite::Result<_>>()?)
}

fn standing(row: &Row, column: usize) -> rusqlite::Result<Standing> {
    Ok(match row.get_ref(column)?.as_str()? {
        "admitted" => Standing::Admitted,
        "at_door" => Standing::AtDoor,
        // Anything unexpected locks the person out instead of letting them in.
        _ => Standing::Banished,
    })
}

pub fn valid_name(name: &str) -> Result<String> {
    let name = name.trim().to_lowercase();
    let allowed = |letter: char| letter.is_ascii_alphanumeric() || letter == '-' || letter == '_';
    ensure!(
        (1..=32).contains(&name.len()) && name.chars().all(allowed) && name != "hall",
        "A name needs 1 to 32 letters, digits, - or _, and can't be \"hall\"."
    );
    Ok(name)
}

fn line(value: &str) -> Result<String> {
    text(value, MAX_LINE, false)
}

/// Removes characters that could disguise who wrote what.
fn text(value: &str, max: usize, keep_lines: bool) -> Result<String> {
    let disguise = |letter: char| {
        letter.is_control() && !(keep_lines && matches!(letter, '\n' | '\t'))
            || matches!(letter, '\u{200e}' | '\u{200f}' | '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let value = value.replace(disguise, " ").trim().to_owned();
    ensure!(value.len() <= max, "That is too long: {} bytes, the limit is {max}.", value.len());
    Ok(value)
}

fn secret() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)?;
    Ok(HEXLOWER.encode(&bytes))
}

/// Secrets are 256 random bits, so a fast hash is enough.
fn hash(secret: &str) -> String {
    HEXLOWER.encode(&Sha256::digest(secret))
}

/// A panic elsewhere can't leave a half-made change behind, because every change is a transaction.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
