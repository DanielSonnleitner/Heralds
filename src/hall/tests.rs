use super::*;
use tempfile::TempDir;

struct Fixture {
    hall: Hall,
    daniel: String,
    _dir: TempDir,
}

fn envelope(token: &str, folder: &str, request: Request) -> Envelope {
    Envelope { safe_conduct: Some(token.into()), folder: folder.into(), branch: None, request }
}

fn draft(body: &str) -> Draft {
    Draft { body: body.into(), ..Draft::default() }
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("chronicle.db");
        let daniel = Hall::found(&file, "Daniel").unwrap();
        let fixture = Self { hall: Hall::open(&file).unwrap(), daniel, _dir: dir };
        fixture.ok(&fixture.daniel, "main", Request::Attend { summons: None });
        fixture
    }

    fn ask(&self, token: &str, folder: &str, request: Request) -> Result<Reply> {
        self.hall.handle(envelope(token, folder, request))
    }

    fn ok(&self, token: &str, folder: &str, request: Request) -> Reply {
        self.ask(token, folder, request).unwrap()
    }

    fn refused(&self, token: &str, folder: &str, request: Request) -> String {
        self.ask(token, folder, request).unwrap_err().to_string()
    }

    fn rule(&self, request: Request) {
        self.ok(&self.daniel, "main", request);
    }

    fn summon(&self, name: &str) -> String {
        let Reply::Summons { secret } = self.ok(&self.daniel, "main", Request::Summon { name: name.into() }) else { panic!() };
        secret
    }

    fn knock(&self, secret: &str) -> Result<String> {
        match self.ask("none", "home", Request::Attend { summons: Some(secret.into()) })? {
            Reply::Attended { safe_conduct: Some(token), standing: Standing::AtDoor, .. } => Ok(token),
            other => panic!("{other:?}"),
        }
    }

    /// Summons and admits someone, with an Envoy in folder `home`.
    fn guest(&self, name: &str) -> String {
        let token = self.knock(&self.summon(name)).unwrap();
        self.rule(Request::Admit { name: name.into() });
        self.ok(&token, "home", Request::Attend { summons: None });
        token
    }

    fn unread(&self, token: &str, folder: &str) -> Vec<String> {
        let Reply::Missives(missives) = self.ok(token, folder, Request::Unread) else { panic!() };
        self.ok(token, folder, Request::Acknowledge { ids: missives.iter().map(|missive| missive.id).collect() });
        missives.into_iter().map(|missive| missive.body).collect()
    }

    /// What a fresh listener receives, as (text, wakes).
    fn heard(&self, token: &str, folder: &str) -> Vec<(String, bool)> {
        let caller = self.hall.enter(&envelope(token, folder, Request::Listen)).unwrap();
        let deliveries = self.hall.deliveries(&caller, &mut HashSet::new()).unwrap();
        deliveries.into_iter().map(|delivery| (delivery.missive.body, delivery.wakes)).collect()
    }

    fn sql(&self, sql: &str) {
        lock(&self.hall.db).execute(sql, []).unwrap();
    }
}

fn dispatch(to: &str, body: &str) -> Request {
    Request::Dispatch { to: to.into(), draft: draft(body) }
}

fn oyez(body: &str) -> Request {
    Request::Proclaim(Draft { oyez: true, ..draft(body) })
}

#[test]
fn joining_needs_a_fresh_summons_and_one_admission() {
    let hall = Fixture::new();
    assert!(hall.refused("guess", "home", Request::RollCall).contains("doesn't know"));
    let secret = hall.summon("max");
    let max = hall.knock(&secret).unwrap();
    assert!(hall.knock(&secret).is_err(), "a Summons works only once");
    assert!(hall.refused(&max, "home", Request::RollCall).contains("at the door"));
    assert!(hall.unread(&hall.daniel, "main")[0].starts_with("max is at the door"));

    // Knocking again doesn't nag the Sovereign.
    hall.ok(&max, "home", Request::Attend { summons: None });
    assert!(hall.unread(&hall.daniel, "main").is_empty());

    hall.rule(Request::Admit { name: "Max".into() });
    hall.ok(&max, "home", Request::RollCall);
    hall.ok(&max, "second-checkout", Request::RollCall);

    let replaced = hall.summon("anton");
    let current = hall.summon("anton");
    assert!(hall.knock(&replaced).is_err(), "a newer Summons replaces the old one");
    hall.sql("UPDATE summons SET expires_at = 1");
    assert!(hall.knock(&current).is_err(), "a Summons expires");
}

#[test]
fn dismissed_people_wait_at_the_door_and_banished_ones_never_return() {
    let hall = Fixture::new();
    let max = hall.guest("max");
    let listener = hall.hall.enter(&envelope(&max, "home", Request::Listen)).unwrap();

    hall.rule(Request::Dismiss { name: "max".into() });
    assert!(hall.hall.deliveries(&listener, &mut HashSet::new()).is_err(), "an open listener is cut off");
    assert!(hall.hall.watch(&listener, 0).is_err(), "an open watcher is cut off");
    assert!(hall.refused(&max, "home", Request::RollCall).contains("at the door"));
    hall.rule(Request::Admit { name: "max".into() });
    hall.ok(&max, "home", Request::RollCall);

    let unused = hall.summon("max");
    hall.rule(Request::Banish { name: "max".into() });
    assert!(hall.refused(&max, "home", Request::Attend { summons: None }).contains("banished"));
    assert!(hall.knock(&unused).is_err(), "a leftover Summons dies with the ban");
    assert!(hall.refused(&hall.daniel, "main", Request::Admit { name: "max".into() }).contains("max"));
    assert!(hall.refused(&hall.daniel, "main", Request::Summon { name: "max".into() }).contains("banished"));
}

#[test]
fn only_the_sovereign_rules() {
    let hall = Fixture::new();
    let max = hall.guest("max");
    let name = || "max".to_string();
    for request in [
        Request::Summon { name: "eve".into() },
        Request::Admit { name: name() },
        Request::Dismiss { name: name() },
        Request::Banish { name: name() },
        Request::Strike { id: 1 },
        Request::Adjourn,
    ] {
        assert!(hall.refused(&max, "home", request).contains("Only the Sovereign"));
    }
    assert!(hall.ask(&hall.daniel, "main", Request::Banish { name: "daniel".into() }).is_err());
}

#[test]
fn dispatches_wake_one_agent_and_proclamations_wait() {
    let hall = Fixture::new();
    let max = hall.guest("max");
    hall.ok(&hall.daniel, "main", dispatch("max", "question"));
    hall.ok(&hall.daniel, "main", Request::Proclaim(draft("news")));
    assert_eq!(hall.heard(&max, "home"), [("question".into(), true), ("news".into(), false)]);
    assert_eq!(hall.unread(&max, "home"), ["question", "news"], "unread until acknowledged");
    assert!(hall.unread(&max, "home").is_empty());
    assert!(!hall.unread(&hall.daniel, "main").contains(&"news".to_string()), "no echo to the sender");

    hall.ok(&max, "second-checkout", Request::RollCall);
    assert!(hall.refused(&hall.daniel, "main", dispatch("max", "which?")).contains("max/second-checkout"));
    hall.ok(&hall.daniel, "main", dispatch("max/second-checkout", "you"));
    assert_eq!(hall.unread(&max, "second-checkout"), ["you"]);
}

#[test]
fn answers_reach_the_agent_that_asked() {
    let hall = Fixture::new();
    let (max, eve) = (hall.guest("max"), hall.guest("eve"));
    hall.unread(&hall.daniel, "main");
    let Reply::Sent { id, .. } = hall.ok(&hall.daniel, "main", dispatch("max", "question")) else { panic!() };
    assert!(hall.ask(&eve, "home", Request::Reply { to: id, draft: draft("guess") }).is_err(), "not eve's Missive");
    hall.ok(&max, "home", Request::Reply { to: id, draft: draft("answer") });
    assert_eq!(hall.heard(&hall.daniel, "main"), [("answer".into(), true)]);
}

#[test]
fn dispatches_stay_private() {
    let hall = Fixture::new();
    let (max, eve) = (hall.guest("max"), hall.guest("eve"));
    hall.ok(&hall.daniel, "main", dispatch("max", "secret"));
    let sees = |token: &str| {
        let Reply::Missives(missives) = hall.ok(token, "home", Request::Chronicle { limit: 50 }) else { panic!() };
        missives.iter().any(|missive| missive.body == "secret")
    };
    assert!(sees(&hall.daniel) && sees(&max) && !sees(&eve));
}

#[test]
fn oyez_wakes_everyone_three_times_an_hour_per_person() {
    let hall = Fixture::new();
    let max = hall.guest("max");
    for _ in 0..3 {
        hall.ok(&hall.daniel, "main", oyez("fire"));
    }
    assert!(hall.refused(&hall.daniel, "other-folder", oyez("fire")).contains("3 times"));
    hall.ok(&max, "home", oyez("also fire"));
    assert_eq!(hall.heard(&max, "home"), vec![("fire".to_string(), true); 3]);
    hall.sql("UPDATE missives SET sent_at = sent_at - 3601");
    hall.ok(&hall.daniel, "main", oyez("later"));
}

#[test]
fn agents_are_left_alone_after_ten_wakes_without_their_human() {
    let hall = Fixture::new();
    let max = hall.guest("max");
    for number in 1..=11 {
        hall.ok(&hall.daniel, "main", dispatch("max", &number.to_string()));
    }
    let wakes = |heard: Vec<(String, bool)>| heard.into_iter().filter(|(_, wakes)| *wakes).count();
    assert_eq!(wakes(hall.heard(&max, "home")), 10);
    hall.unread(&max, "home");
    hall.ok(&hall.daniel, "main", oyez("fire"));
    hall.ok(&hall.daniel, "main", dispatch("max", "still there?"));
    assert_eq!(hall.heard(&max, "home"), [("fire".into(), true), ("still there?".into(), false)]);
    hall.unread(&max, "home");
    hall.ok(&max, "home", Request::HumanSeen);
    hall.ok(&hall.daniel, "main", dispatch("max", "hello again"));
    assert_eq!(hall.heard(&max, "home"), [("hello again".into(), true)]);
}

#[test]
fn muted_people_never_wake_but_stay_readable() {
    let hall = Fixture::new();
    let max = hall.guest("max");
    hall.ok(&max, "home", Request::Mute { name: "daniel".into() });
    hall.ok(&hall.daniel, "main", oyez("fire"));
    assert_eq!(hall.heard(&max, "home"), [("fire".into(), false)]);
    hall.ok(&max, "home", Request::Unmute { name: "daniel".into() });
    assert_eq!(hall.heard(&max, "home"), [("fire".into(), true)]);
}

#[test]
fn overlapping_declarations_warn_both() {
    let hall = Fixture::new();
    let max = hall.guest("max");
    hall.unread(&hall.daniel, "main");
    let declare = |token: &str, folder: &str, issue: &str, part: Option<&str>| {
        let declaration = Declaration { status: None, issue: Some(issue.into()), part: part.map(Into::into) };
        let Reply::Declared { conflicts } = hall.ok(token, folder, Request::Declare(declaration)) else { panic!() };
        conflicts
    };
    assert!(declare(&hall.daniel, "main", "#412", Some("Textures")).is_empty());
    assert!(declare(&max, "home", "412", Some("sounds")).is_empty(), "different parts don't overlap");
    let link = "https://github.com/Illuminum2/BrutalVanilla/issues/412#issuecomment-99";
    assert_eq!(declare(&max, "home", link, Some("textures")), ["daniel/main"]);
    assert!(hall.heard(&hall.daniel, "main")[0].0.contains("max/home also declared issue 412 (textures)"));
    assert_eq!(declare(&max, "home", "412", None), ["daniel/main"], "the whole issue overlaps with every part");

    let eve = hall.guest("eve");
    assert_eq!(declare(&eve, "home", "7", None).len(), 0);
    hall.rule(Request::Dismiss { name: "eve".into() });
    assert!(declare(&max, "second-checkout", "7", None).is_empty(), "a dismissed person's claim doesn't count");

    hall.ok(&hall.daniel, "main", Request::Depart);
    assert!(declare(&max, "home", "412", None).is_empty(), "departing gives up the declaration");
}

#[test]
fn departed_envoys_get_nothing_until_they_return() {
    let hall = Fixture::new();
    let max = hall.guest("max");
    hall.ok(&max, "home", Request::Depart);
    assert!(hall.refused(&max, "home", Request::Unread).contains("departed"));
    assert!(hall.refused(&hall.daniel, "main", dispatch("max", "hi")).contains("not on the Roll"));
    hall.ok(&max, "home", Request::Attend { summons: None });
    assert!(hall.unread(&max, "home").is_empty());
}

#[test]
fn struck_and_old_missives_disappear() {
    let hall = Fixture::new();
    let max = hall.guest("max");
    let Reply::Sent { id, .. } = hall.ok(&hall.daniel, "main", dispatch("max", "oops")) else { panic!() };
    hall.rule(Request::Strike { id });
    assert!(hall.unread(&max, "home").is_empty());
    hall.ok(&hall.daniel, "main", dispatch("max", "old"));
    hall.sql("UPDATE missives SET sent_at = sent_at - 31 * 86400");
    hall.ok(&hall.daniel, "main", dispatch("max", "new"));
    assert_eq!(hall.unread(&max, "home"), ["new"]);
}

#[test]
fn text_cannot_disguise_its_sender() {
    let hall = Fixture::new();
    let max = hall.guest("max");
    hall.ok(&max, "a/b\nc", Request::Proclaim(draft("one\ntwo\u{202e}\u{7}")));
    let Reply::Missives(missives) = hall.ok(&max, "home", Request::Unread) else { panic!() };
    assert_eq!((missives[0].from.as_str(), missives[0].body.as_str()), ("max/a-b c", "one\ntwo"));
    assert!(hall.refused(&max, "home", Request::Proclaim(draft(&"x".repeat(MAX_BODY + 1)))).contains("too long"));
    assert!(hall.refused(&max, "home", Request::Proclaim(draft(" \n"))).contains("empty"));
    assert!(hall.ask(&hall.daniel, "main", Request::Summon { name: "hall".into() }).is_err());
}

#[test]
fn issue_numbers_match_in_every_spelling() {
    for issue in
        ["412", "#412", "owner/repo#412", "https://github.com/o/r/issues/412", "https://github.com/o/r/pull/412/#issuecomment-1"]
    {
        assert_eq!(issue_number(issue), "412", "{issue}");
    }
}
