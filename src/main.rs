use std::{fs, path::PathBuf, time::Duration};

use iced::futures::{Stream, stream};
use iced::widget::{button, column, container, row, scrollable, text, text_input};
use iced::{Element, Fill, Task};
use matrix_sdk::{
    Client,
    authentication::matrix::MatrixSession,
    config::SyncSettings,
    room::MessagesOptions,
    ruma::{
        OwnedRoomId, UInt,
        events::{
            AnySyncMessageLikeEvent, AnySyncTimelineEvent,
            room::message::{MessageType, RoomMessageEventContent},
        },
    },
};

fn main() -> iced::Result {
    iced::application(App::boot, App::update, App::view)
        .title("Tavern")
        .run()
}

fn data_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").expect("HOME not set")).join(".tavern")
}

#[derive(Debug, Clone)]
struct RoomItem {
    id: OwnedRoomId,
    name: String,
}

#[derive(Debug, Clone)]
struct Line {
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
    selected: Option<OwnedRoomId>,
    lines: Vec<Line>,
    draft: String,
}

#[derive(Debug, Clone)]
enum Msg {
    Homeserver(String),
    User(String),
    Password(String),
    Login,
    LoggedIn(Result<Client, String>),
    Synced(Result<(), String>),
    Rooms(Vec<RoomItem>),
    Select(OwnedRoomId),
    Lines(OwnedRoomId, Result<Vec<Line>, String>),
    Draft(String),
    Send,
    Sent(Result<(), String>),
}

impl App {
    fn boot() -> (Self, Task<Msg>) {
        let mut app = App { homeserver: "matrix.org".into(), ..Default::default() };
        if data_dir().join("session.json").exists() {
            app.status = "Restoring session…".into();
            return (app, Task::perform(restore(), |r| Msg::LoggedIn(r.map_err(|e| e.to_string()))));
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
                return Task::run(sync_loop(client), Msg::Synced);
            }
            Msg::Synced(Err(e)) => self.status = format!("Sync error: {e}"),
            Msg::Synced(Ok(())) => {
                self.status.clear();
                let client = self.client.clone().unwrap();
                let mut tasks = vec![Task::perform(load_rooms(client.clone()), Msg::Rooms)];
                // ponytail: refetches the open room's last 50 events on every sync; switch to
                // matrix-sdk-ui Timeline when we need scrollback, edits or reactions.
                if let Some(id) = self.selected.clone() {
                    tasks.push(load_lines_task(client, id));
                }
                return Task::batch(tasks);
            }
            Msg::Rooms(rooms) => self.rooms = rooms,
            Msg::Select(id) => {
                self.selected = Some(id.clone());
                self.lines.clear();
                return load_lines_task(self.client.clone().unwrap(), id);
            }
            Msg::Lines(id, res) if Some(&id) == self.selected.as_ref() => match res {
                Ok(lines) => self.lines = lines,
                Err(e) => self.status = format!("Could not load messages: {e}"),
            },
            Msg::Lines(..) => {} // stale response for a room we already left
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

        let sidebar = scrollable(column(self.rooms.iter().map(|r| {
            let label = if Some(&r.id) == self.selected.as_ref() { format!("# {}", r.name) } else { r.name.clone() };
            button(text(label)).style(button::text).width(Fill).on_press(Msg::Select(r.id.clone())).into()
        })))
        .width(240);

        let timeline = scrollable(
            column(self.lines.iter().map(|l| column![text(&l.sender).size(12), text(&l.body)].into())).spacing(10),
        )
        .anchor_bottom()
        .height(Fill)
        .width(Fill);

        let mut composer = text_input("Message", &self.draft);
        if self.selected.is_some() {
            composer = composer.on_input(Msg::Draft).on_submit(Msg::Send);
        }

        let main = column![timeline, composer, text(&self.status).size(12)].spacing(8).padding(8);
        row![sidebar, main].height(Fill).into()
    }
}

async fn login(homeserver: String, user: String, password: String) -> anyhow::Result<Client> {
    let dir = data_dir();
    // A new login is a new E2EE device, so an old crypto store would not match it.
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    restrict(&dir)?;

    let client = Client::builder()
        .server_name_or_homeserver_url(homeserver)
        .sqlite_store(dir.join("store"), None)
        .build()
        .await?;
    client
        .matrix_auth()
        .login_username(&user, &password)
        .initial_device_display_name("Tavern")
        .await?;

    let session = client.matrix_auth().session().expect("logged in");
    let saved = serde_json::json!({ "homeserver": client.homeserver().to_string(), "session": session });
    fs::write(dir.join("session.json"), saved.to_string())?;
    Ok(client)
}

async fn restore() -> anyhow::Result<Client> {
    let dir = data_dir();
    let saved: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("session.json"))?)?;
    let session: MatrixSession = serde_json::from_value(saved["session"].clone())?;
    let homeserver = saved["homeserver"].as_str().ok_or_else(|| anyhow::anyhow!("session.json has no homeserver"))?;

    let client = Client::builder()
        .homeserver_url(homeserver)
        .sqlite_store(dir.join("store"), None)
        .build()
        .await?;
    client.restore_session(session).await?;
    Ok(client)
}

// ponytail: access token and store sit unencrypted in a 0700 dir; put a store
// passphrase in the OS keychain (keyring crate) before a public release.
#[cfg(unix)]
fn restrict(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict(_: &std::path::Path) -> std::io::Result<()> {
    Ok(())
}

fn sync_loop(client: Client) -> impl Stream<Item = Result<(), String>> {
    stream::unfold(client, |client| async move {
        let settings = SyncSettings::default().timeout(Duration::from_secs(30));
        let res = match client.sync_once(settings).await {
            Ok(_) => Ok(()),
            Err(e) => {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Err(e.to_string())
            }
        };
        Some((res, client))
    })
}

async fn load_rooms(client: Client) -> Vec<RoomItem> {
    let mut rooms = Vec::new();
    // ponytail: spaces are hidden, not grouped; Discord-style space sidebar is the next step.
    for room in client.joined_rooms().into_iter().filter(|r| !r.is_space()) {
        let name = match room.display_name().await {
            Ok(n) => n.to_string(),
            Err(_) => room.room_id().to_string(),
        };
        rooms.push(RoomItem { id: room.room_id().to_owned(), name });
    }
    rooms.sort_by_key(|r| r.name.to_lowercase());
    rooms
}

fn load_lines_task(client: Client, id: OwnedRoomId) -> Task<Msg> {
    Task::perform(load_lines(client, id.clone()), move |r| Msg::Lines(id.clone(), r.map_err(|e| e.to_string())))
}

async fn load_lines(client: Client, id: OwnedRoomId) -> anyhow::Result<Vec<Line>> {
    let room = client.get_room(&id).ok_or_else(|| anyhow::anyhow!("unknown room"))?;
    let mut opts = MessagesOptions::backward();
    opts.limit = UInt::from(50u32);
    let page = room.messages(opts).await?;

    Ok(page
        .chunk
        .iter()
        .rev()
        .filter_map(|ev| {
            let ev = ev.raw().deserialize().ok()?;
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
            Some(Line { sender, body })
        })
        .collect())
}

async fn send(client: Client, id: OwnedRoomId, body: String) -> anyhow::Result<()> {
    let room = client.get_room(&id).ok_or_else(|| anyhow::anyhow!("unknown room"))?;
    room.send(RoomMessageEventContent::text_plain(body)).await?;
    Ok(())
}
