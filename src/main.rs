use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    time::Duration,
};

use iced::futures::{Stream, stream};
use iced::widget::{button, column, container, row, scrollable, text, text_input};
use iced::{Element, Fill, Task};
use matrix_sdk::{
    Client, Room,
    authentication::matrix::MatrixSession,
    config::SyncSettings,
    encryption::{BackupDownloadStrategy, EncryptionSettings, recovery::RecoveryState},
    deserialized_responses::SyncOrStrippedState,
    room::MessagesOptions,
    ruma::{
        OwnedRoomId, UInt,
        events::{
            AnySyncMessageLikeEvent, AnySyncTimelineEvent, SyncStateEvent,
            room::message::{MessageType, RoomMessageEventContent},
            space::child::SpaceChildEventContent,
        },
    },
};

fn main() -> iced::Result {
    iced::application(App::boot, App::update, App::view)
        .title("Tavern")
        .run()
}

/// `TAVERN_DIR` picks a profile, so two accounts can run side by side.
fn data_dir() -> PathBuf {
    match std::env::var_os("TAVERN_DIR") {
        Some(dir) => dir.into(),
        None => PathBuf::from(std::env::var("HOME").expect("HOME not set")).join(".tavern"),
    }
}

#[derive(Debug, Clone)]
struct RoomItem {
    id: OwnedRoomId,
    name: String,
}

#[derive(Debug, Clone)]
struct SpaceItem {
    id: OwnedRoomId,
    name: String,
    /// Every room reachable from this space, subspaces flattened.
    rooms: HashSet<OwnedRoomId>,
}

#[derive(Debug, Clone)]
struct Line {
    event_id: String,
    sender: String,
    body: String,
}

#[derive(Default)]
struct App {
    homeserver: String,
    user: String,
    password: String,
    status: String,
    client: Option<Client>,
    rooms: Vec<RoomItem>,
    spaces: Vec<SpaceItem>,
    /// None = Home: rooms that belong to no space.
    space: Option<OwnedRoomId>,
    selected: Option<OwnedRoomId>,
    lines: Vec<Line>,
    /// Pagination token for history before `lines`; None once we reach the room's start.
    older: Option<String>,
    draft: String,
    recovery_key: String,
    /// Dropping this stops the sync loop (on logout).
    sync: Option<iced::task::Handle>,
}

#[derive(Debug, Clone)]
enum Msg {
    Homeserver(String),
    User(String),
    Password(String),
    Login,
    LoggedIn(Result<Client, String>),
    /// Ok carries the joined rooms this sync touched.
    Synced(Result<Vec<OwnedRoomId>, String>),
    Lists(Vec<RoomItem>, Vec<SpaceItem>),
    SelectSpace(Option<OwnedRoomId>),
    Select(OwnedRoomId),
    /// Newest page of the room.
    Lines(OwnedRoomId, Result<Page, String>),
    LoadOlder,
    Older(OwnedRoomId, Result<Page, String>),
    Draft(String),
    Send,
    Sent(Result<(), String>),
    RecoveryKey(String),
    Recover,
    Recovered(Result<(), String>),
    Logout,
    LoggedOut,
}

impl App {
    fn boot() -> (Self, Task<Msg>) {
        let mut app = App { homeserver: "matrix.org".into(), ..Default::default() };
        match keychain().and_then(|k| k.get_password()) {
            Ok(saved) => {
                app.status = "Restoring session…".into();
                return (app, Task::perform(restore(saved), |r| Msg::LoggedIn(r.map_err(|e| e.to_string()))));
            }
            Err(keyring::Error::NoEntry) => {}
            Err(e) => app.status = format!("Keychain unavailable: {e}"),
        }
        (app, Task::none())
    }

    fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Homeserver(s) => self.homeserver = s,
            Msg::User(s) => self.user = s,
            Msg::Password(s) => self.password = s,
            Msg::Login => {
                self.status = "Logging in…".into();
                let (hs, user, pw) = (self.homeserver.clone(), self.user.clone(), std::mem::take(&mut self.password));
                return Task::perform(login(hs, user, pw), |r| Msg::LoggedIn(r.map_err(|e| e.to_string())));
            }
            Msg::LoggedIn(Err(e)) => self.status = format!("Login failed: {e}"),
            Msg::LoggedIn(Ok(client)) => {
                self.status = "Syncing…".into();
                self.client = Some(client.clone());
                let (task, handle) = Task::run(sync_loop(client), Msg::Synced).abortable();
                self.sync = Some(handle.abort_on_drop());
                return task;
            }
            Msg::Synced(Err(e)) => self.status = format!("Sync error: {e}"),
            Msg::Synced(Ok(touched)) => {
                self.status.clear();
                let client = self.client.clone().unwrap();
                let mut tasks = vec![Task::perform(load_lists(client.clone()), |(r, s)| Msg::Lists(r, s))];
                // ponytail: refetches the open room's last 50 events when it changes; switch to
                // matrix-sdk-ui Timeline when we need edits, reactions or local echo.
                if let Some(id) = self.selected.clone().filter(|id| touched.contains(id)) {
                    tasks.push(load_lines_task(client, id));
                }
                return Task::batch(tasks);
            }
            Msg::Lists(rooms, spaces) => {
                self.rooms = rooms;
                self.spaces = spaces;
                if self.space.as_ref().is_some_and(|s| !self.spaces.iter().any(|x| &x.id == s)) {
                    self.space = None; // we left that space
                }
            }
            Msg::SelectSpace(space) => self.space = space,
            Msg::Select(id) => {
                self.selected = Some(id.clone());
                self.lines.clear();
                self.older = None;
                return load_lines_task(self.client.clone().unwrap(), id);
            }
            Msg::Lines(id, res) if Some(&id) == self.selected.as_ref() => match res {
                Ok(page) => {
                    if !merge_latest(&mut self.lines, page.lines) {
                        self.older = page.older; // no overlap: history restarted from this page
                    }
                }
                Err(e) => self.status = format!("Could not load messages: {e}"),
            },
            Msg::Older(id, res) if Some(&id) == self.selected.as_ref() => match res {
                Ok(page) => {
                    self.lines.splice(0..0, page.lines);
                    self.older = page.older;
                }
                Err(e) => self.status = format!("Could not load history: {e}"),
            },
            Msg::Lines(..) | Msg::Older(..) => {} // stale response for a room we already left
            Msg::LoadOlder => {
                let (Some(client), Some(id), Some(from)) = (self.client.clone(), self.selected.clone(), self.older.take())
                else {
                    return Task::none();
                };
                return Task::perform(load_page(client, id.clone(), Some(from)), move |r| {
                    Msg::Older(id.clone(), r.map_err(|e| e.to_string()))
                });
            }
            Msg::Draft(s) => self.draft = s,
            Msg::Send => {
                let (Some(client), Some(id)) = (self.client.clone(), self.selected.clone()) else {
                    return Task::none();
                };
                if self.draft.trim().is_empty() {
                    return Task::none();
                }
                let body = std::mem::take(&mut self.draft);
                return Task::perform(send(client, id, body), |r| Msg::Sent(r.map_err(|e| e.to_string())));
            }
            Msg::Sent(Ok(())) => {}
            Msg::Sent(Err(e)) => self.status = format!("Send failed: {e}"),
            Msg::RecoveryKey(s) => self.recovery_key = s,
            Msg::Recover => {
                let client = self.client.clone().unwrap();
                let key = std::mem::take(&mut self.recovery_key);
                self.status = "Unlocking history…".into();
                return Task::perform(
                    async move { client.encryption().recovery().recover(key.trim()).await },
                    |r| Msg::Recovered(r.map_err(|e| e.to_string())),
                );
            }
            Msg::Logout => {
                let client = self.client.take().unwrap();
                *self = App { homeserver: self.homeserver.clone(), user: self.user.clone(), ..Default::default() };
                // Clear local secrets even if the server call fails: the user asked to be logged out here.
                return Task::perform(
                    async move {
                        let _ = client.logout().await;
                        let _ = keychain().and_then(|k| k.delete_credential());
                        let _ = fs::remove_dir_all(data_dir());
                    },
                    |()| Msg::LoggedOut,
                );
            }
            Msg::LoggedOut => {}
            Msg::Recovered(Err(e)) => self.status = format!("Recovery failed: {e}"),
            Msg::Recovered(Ok(())) => {
                // Keys come from the backup as each event fails to decrypt, so a reopened
                // room may need one more refresh before old messages show.
                self.status = "History unlocked. Reopen a room if it still shows encrypted messages.".into();
                if let Some(id) = self.selected.clone() {
                    return load_lines_task(self.client.clone().unwrap(), id);
                }
            }
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Msg> {
        if self.client.is_none() {
            let form = column![
                text("Tavern").size(32),
                text_input("Homeserver", &self.homeserver).on_input(Msg::Homeserver),
                text_input("Username", &self.user).on_input(Msg::User),
                text_input("Password", &self.password)
                    .secure(true)
                    .on_input(Msg::Password)
                    .on_submit(Msg::Login),
                button("Log in").on_press(Msg::Login),
                text(&self.status),
            ]
            .spacing(12)
            .max_width(360);
            return container(form).center(Fill).into();
        }

        let space_button = |label: String, target: Option<OwnedRoomId>| {
            let style = if target == self.space { button::primary } else { button::secondary };
            button(text(label).center()).style(style).width(48).height(48).on_press(Msg::SelectSpace(target))
        };
        let space_bar = scrollable(
            column(std::iter::once(space_button("⌂".into(), None).into()).chain(
                self.spaces.iter().map(|s| space_button(initials(&s.name), Some(s.id.clone())).into()),
            ))
            .spacing(8)
            .padding(8),
        )
        .height(Fill);
        let space_bar = column![space_bar, container(button("⏻").style(button::text).on_press(Msg::Logout)).padding(8)];

        let visible: Box<dyn Fn(&RoomItem) -> bool> = match self.spaces.iter().find(|s| Some(&s.id) == self.space.as_ref()) {
            Some(space) => Box::new(|r| space.rooms.contains(&r.id)),
            None => Box::new(|r| !self.spaces.iter().any(|s| s.rooms.contains(&r.id))),
        };
        let room_list = scrollable(column(self.rooms.iter().filter(|r| visible(r)).map(|r| {
            let label = if Some(&r.id) == self.selected.as_ref() { format!("# {}", r.name) } else { r.name.clone() };
            button(text(label)).style(button::text).width(Fill).on_press(Msg::Select(r.id.clone())).into()
        })))
        .width(220);

        let timeline = scrollable(
            column(
                self.older
                    .is_some()
                    .then(|| button("Load older").style(button::text).on_press(Msg::LoadOlder).into())
                    .into_iter()
                    .chain(self.lines.iter().map(|l| column![text(&l.sender).size(12), text(&l.body)].into())),
            )
            .spacing(10),
        )
        .anchor_bottom()
        .height(Fill)
        .width(Fill);

        let mut composer = text_input("Message", &self.draft);
        if self.selected.is_some() {
            composer = composer.on_input(Msg::Draft).on_submit(Msg::Send);
        }

        let mut main = column![timeline, composer, text(&self.status).size(12)].spacing(8).padding(8);
        let needs_recovery = self.client.as_ref().is_some_and(|c| c.encryption().recovery().state() == RecoveryState::Incomplete);
        if needs_recovery {
            main = main.push(row![
                text_input("Recovery key, to read older encrypted messages", &self.recovery_key)
                    .secure(true)
                    .on_input(Msg::RecoveryKey)
                    .on_submit(Msg::Recover),
                button("Unlock").on_press(Msg::Recover),
            ]
            .spacing(8));
        }
        row![space_bar, room_list, main].height(Fill).into()
    }
}

async fn login(homeserver: String, user: String, password: String) -> anyhow::Result<Client> {
    let dir = data_dir();
    // A new login is a new E2EE device, so an old crypto store would not match it.
    let _ = keychain().and_then(|k| k.delete_credential());
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    restrict(&dir)?;

    let passphrase: String = rand::Rng::sample_iter(rand::thread_rng(), rand::distributions::Alphanumeric)
        .take(43) // ~256 bits
        .map(char::from)
        .collect();
    let client = client_builder(&passphrase).server_name_or_homeserver_url(homeserver).build().await?;
    client
        .matrix_auth()
        .login_username(&user, &password)
        .initial_device_display_name("Tavern")
        .await?;

    let session = client.matrix_auth().session().expect("logged in");
    let saved = serde_json::json!({
        "homeserver": client.homeserver().to_string(),
        "session": session,
        "passphrase": passphrase,
    });
    keychain()?.set_password(&saved.to_string())?;
    Ok(client)
}

fn client_builder(passphrase: &str) -> matrix_sdk::ClientBuilder {
    Client::builder()
        .sqlite_store(data_dir().join("store"), Some(passphrase))
        .with_encryption_settings(EncryptionSettings {
            auto_enable_cross_signing: true,
            auto_enable_backups: true,
            backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
        })
}

/// Access token and store passphrase live in the OS keychain, never on disk.
fn keychain() -> keyring::Result<keyring::Entry> {
    keyring::Entry::new("tavern", &data_dir().to_string_lossy())
}

async fn restore(saved: String) -> anyhow::Result<Client> {
    let saved: serde_json::Value = serde_json::from_str(&saved)?;
    let session: MatrixSession = serde_json::from_value(saved["session"].clone())?;
    let field = |k: &str| saved[k].as_str().ok_or_else(|| anyhow::anyhow!("keychain entry has no {k}"));

    let client = client_builder(field("passphrase")?).homeserver_url(field("homeserver")?).build().await?;
    client.restore_session(session).await?;
    Ok(client)
}

#[cfg(unix)]
fn restrict(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict(_: &std::path::Path) -> std::io::Result<()> {
    Ok(())
}

fn sync_loop(client: Client) -> impl Stream<Item = Result<Vec<OwnedRoomId>, String>> {
    stream::unfold(client, |client| async move {
        let settings = SyncSettings::default().timeout(Duration::from_secs(30));
        let res = match client.sync_once(settings).await {
            Ok(r) => Ok(r.rooms.joined.into_keys().collect()),
            Err(e) => {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Err(e.to_string())
            }
        };
        Some((res, client))
    })
}

async fn load_lists(client: Client) -> (Vec<RoomItem>, Vec<SpaceItem>) {
    let mut rooms = Vec::new();
    let mut spaces = Vec::new();
    let mut children = HashMap::new();
    for room in client.joined_rooms() {
        let id = room.room_id().to_owned();
        let name = match room.display_name().await {
            Ok(n) => n.to_string(),
            Err(_) => id.to_string(),
        };
        if room.is_space() {
            children.insert(id.clone(), space_children(&room).await);
            spaces.push((id, name));
        } else {
            rooms.push(RoomItem { id, name });
        }
    }
    rooms.sort_by_key(|r| r.name.to_lowercase());

    // Like Discord, only top-level spaces get an icon; subspaces fold into their parent.
    // ponytail: spaces that only nest inside each other (a cycle) vanish from the bar.
    let nested: HashSet<_> = children.values().flatten().cloned().collect();
    let mut spaces: Vec<_> = spaces
        .into_iter()
        .filter(|(id, _)| !nested.contains(id))
        .map(|(id, name)| SpaceItem { rooms: descendants(&id, &children), id, name })
        .collect();
    spaces.sort_by_key(|s| s.name.to_lowercase());
    (rooms, spaces)
}

async fn space_children(space: &Room) -> Vec<OwnedRoomId> {
    let Ok(events) = space.get_state_events_static::<SpaceChildEventContent>().await else {
        return Vec::new();
    };
    events
        .into_iter()
        .filter_map(|raw| match raw.deserialize().ok()? {
            // A child without `via` is a removed child (spec: m.space.child).
            SyncOrStrippedState::Sync(SyncStateEvent::Original(ev)) if !ev.content.via.is_empty() => {
                Some(ev.state_key)
            }
            _ => None,
        })
        .collect()
}

/// All rooms reachable from `root`. Matrix allows cycles, so track what we've seen.
fn descendants(root: &OwnedRoomId, children: &HashMap<OwnedRoomId, Vec<OwnedRoomId>>) -> HashSet<OwnedRoomId> {
    let mut seen = HashSet::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        for child in children.get(id).into_iter().flatten() {
            if seen.insert(child.clone()) {
                stack.push(child);
            }
        }
    }
    seen
}

fn initials(name: &str) -> String {
    name.split_whitespace().filter_map(|w| w.chars().next()).take(2).collect::<String>().to_uppercase()
}

#[derive(Debug, Clone)]
struct Page {
    lines: Vec<Line>,
    older: Option<String>,
}

fn load_lines_task(client: Client, id: OwnedRoomId) -> Task<Msg> {
    Task::perform(load_page(client, id.clone(), None), move |r| Msg::Lines(id.clone(), r.map_err(|e| e.to_string())))
}

/// Folds the newest page into what we have. Returns false when they don't overlap
/// (more than a page arrived since), in which case `lines` is replaced.
fn merge_latest(lines: &mut Vec<Line>, latest: Vec<Line>) -> bool {
    let overlap = latest.first().and_then(|first| lines.iter().position(|l| l.event_id == first.event_id));
    match overlap {
        Some(pos) => {
            lines.truncate(pos);
            lines.extend(latest);
            true
        }
        None => {
            *lines = latest;
            false
        }
    }
}

/// One page of history ending at `from` (None = newest), oldest line first.
async fn load_page(client: Client, id: OwnedRoomId, from: Option<String>) -> anyhow::Result<Page> {
    let room = client.get_room(&id).ok_or_else(|| anyhow::anyhow!("unknown room"))?;
    let mut opts = MessagesOptions::backward();
    opts.limit = UInt::from(50u32);
    opts.from = from;
    let page = room.messages(opts).await?;

    let lines = page
        .chunk
        .iter()
        .rev()
        .filter_map(|ev| {
            let ev = ev.raw().deserialize().ok()?;
            let event_id = ev.event_id().to_string();
            let sender = ev.sender().to_string();
            let body = match ev {
                AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(m)) => {
                    match &m.as_original()?.content.msgtype {
                        MessageType::Text(t) => t.body.clone(),
                        other => format!("[{}]", other.msgtype()),
                    }
                }
                AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomEncrypted(_)) => {
                    "[encrypted — this device has no key for it]".into()
                }
                _ => return None,
            };
            Some(Line { event_id, sender, body })
        })
        .collect();
    Ok(Page { lines, older: page.end })
}

async fn send(client: Client, id: OwnedRoomId, body: String) -> anyhow::Result<()> {
    let room = client.get_room(&id).ok_or_else(|| anyhow::anyhow!("unknown room"))?;
    room.send(RoomMessageEventContent::text_plain(body)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a homeserver with the fixtures from scripts/dev-server.sh:
    /// `scripts/dev-server.sh && cargo test -- --ignored`
    #[tokio::test]
    #[ignore]
    async fn end_to_end_against_local_homeserver() {
        let dir = std::env::temp_dir().join(format!("tavern-e2e-{}", std::process::id()));
        // SAFETY: the only test that touches the environment.
        unsafe { std::env::set_var("TAVERN_DIR", &dir) };

        let client = login("http://127.0.0.1:8008".into(), "alice".into(), "test-pass-123".into()).await.unwrap();
        client.sync_once(SyncSettings::default()).await.unwrap();

        let (rooms, spaces) = load_lists(client.clone()).await;
        let room = |name: &str| rooms.iter().find(|r| r.name == name).unwrap_or_else(|| panic!("no room {name}")).id.clone();
        let (general, random) = (room("general"), room("random"));
        let space = spaces.iter().find(|s| s.name == "Rust Italia").expect("space in the bar");
        assert!(space.rooms.contains(&general));
        assert!(!spaces.iter().any(|s| s.rooms.contains(&random)), "random belongs on Home");

        let newest = load_page(client.clone(), general.clone(), None).await.unwrap();
        assert_eq!(newest.lines.len(), 50);
        assert_eq!(newest.lines.last().unwrap().body, "general message 60");
        let older = load_page(client.clone(), general.clone(), newest.older.clone()).await.unwrap();
        assert_eq!(older.lines.first().unwrap().body, "general message 1");
        assert_eq!(older.lines.len(), 10);

        send(client.clone(), general.clone(), "hello from tavern".into()).await.unwrap();
        client.sync_once(SyncSettings::default()).await.unwrap();
        let mut lines = [older.lines, newest.lines].concat();
        assert!(merge_latest(&mut lines, load_page(client.clone(), general.clone(), None).await.unwrap().lines));
        assert_eq!(lines.len(), 61, "scrollback kept after a new message");
        assert_eq!(lines.last().unwrap().body, "hello from tavern");
        assert_eq!(lines.last().unwrap().sender, "@alice:localhost");
        drop(client);

        let restored = restore(keychain().unwrap().get_password().unwrap()).await.unwrap();
        restored.sync_once(SyncSettings::default()).await.unwrap();
        assert!(restored.get_room(&general).is_some(), "session restored from keychain");

        restored.logout().await.unwrap();
        keychain().unwrap().delete_credential().unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    fn id(s: &str) -> OwnedRoomId {
        OwnedRoomId::try_from(format!("!{s}:example.org")).unwrap()
    }

    #[test]
    fn descendants_flattens_subspaces_and_survives_cycles() {
        let children = HashMap::from([
            (id("space"), vec![id("general"), id("sub")]),
            (id("sub"), vec![id("dev"), id("space")]), // cycle back to the root
        ]);
        let got = descendants(&id("space"), &children);
        let want = HashSet::from([id("general"), id("sub"), id("dev"), id("space")]);
        assert_eq!(got, want);
    }

    fn line(event_id: &str) -> Line {
        Line { event_id: event_id.into(), sender: String::new(), body: String::new() }
    }

    fn ids(lines: &[Line]) -> Vec<&str> {
        lines.iter().map(|l| l.event_id.as_str()).collect()
    }

    #[test]
    fn merge_latest_keeps_scrollback_when_pages_overlap() {
        let mut lines = vec![line("a"), line("b"), line("c")];
        assert!(merge_latest(&mut lines, vec![line("b"), line("c"), line("d")]));
        assert_eq!(ids(&lines), ["a", "b", "c", "d"]);
    }

    #[test]
    fn merge_latest_replaces_on_gap() {
        let mut lines = vec![line("a"), line("b")];
        assert!(!merge_latest(&mut lines, vec![line("x"), line("y")]));
        assert_eq!(ids(&lines), ["x", "y"]);
    }

    #[test]
    fn initials_takes_first_letter_of_two_words() {
        assert_eq!(initials("rust lang italia"), "RL");
        assert_eq!(initials("matrix"), "M");
        assert_eq!(initials(""), "");
    }
}
