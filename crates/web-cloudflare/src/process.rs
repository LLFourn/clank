//! The default Clank web host. Its parent supplies one startup line
//! on a private pipe and keeps that pipe open for the host's lifetime.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{dns, host::Host, tunnel};

#[derive(Deserialize)]
struct Start {
    session: String,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    tunnel: bool,
}

#[derive(Serialize)]
struct Ready<'a> {
    local_url: &'a str,
    connector_url: &'a str,
    credential: &'a str,
    admin_credential: &'a str,
    public_url: Option<&'a str>,
}

/// What follows [`Ready`] on the pipe: one line now and one for each
/// change, so the owner shows the condition as it is, not as it was at
/// the start.
#[derive(Serialize)]
struct Update {
    /// What the owner must be told, such as browsers a new token signed
    /// out; `None` once a sign-in has made it moot.
    notice: Option<String>,
}

/// What a [`StoreWatch`] tells its host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreEvent {
    /// The store was written.
    Changed,
    /// The watch failed, and says nothing more from now on.
    Lost(String),
}

/// Tells the host when another process writes the browser sessions
/// store, which this crate has no way to watch itself.
pub trait StoreWatch: Send + Sync {
    /// Call `heard` after each write to `file` from now on, and once with
    /// [`StoreEvent::Lost`] if the watch fails, for as long as the
    /// returned guard lives.
    fn watch(
        &self,
        file: &std::path::Path,
        heard: Box<dyn Fn(StoreEvent) + Send + Sync>,
    ) -> anyhow::Result<Box<dyn Send>>;
}

/// The host process, starting any tunnel command through `spawn`,
/// hearing other hosts' session changes through `store`, and holding the
/// user config to `check` whenever it writes it.
pub fn main(
    spawn: std::sync::Arc<dyn tunnel::Spawn>,
    store: std::sync::Arc<dyn StoreWatch>,
    check: clank_user_config::Check,
) {
    let outcome = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|runtime| runtime.block_on(run(spawn, store, check)));
    if let Err(error) = outcome {
        let _ = write_line(&serde_json::json!({"error":format!("{error:#}")}));
        std::process::exit(1);
    }
}

async fn run(
    spawn: std::sync::Arc<dyn tunnel::Spawn>,
    store: std::sync::Arc<dyn StoreWatch>,
    check: clank_user_config::Check,
) -> anyhow::Result<()> {
    let mut stdin = std::io::BufReader::new(std::io::stdin());
    let mut line = String::new();
    anyhow::ensure!(stdin.read_line(&mut line)? > 0, "startup pipe closed");
    anyhow::ensure!(line.len() <= 4096, "startup request too long");
    let start: Start = serde_json::from_str(&line)?;
    anyhow::ensure!(
        !start.session.is_empty() && start.session.len() <= 128,
        "invalid session handle"
    );
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let (stop, stopped) = tokio::sync::watch::channel(false);
    std::thread::spawn(move || {
        line.clear();
        let _ = stdin.read_line(&mut line);
        let _ = stop.send(true);
    });

    let host = Host::start(start.port, start.session, home.clone(), check).await?;
    let _store_watch = match home.clone() {
        Some(home) => {
            let door = host.door.clone();
            Some(tokio::task::spawn_blocking(move || watch_sessions(&*store, &home, door)).await??)
        }
        None => None,
    };
    let mut active_tunnel = None;
    let outcome = async {
        let port = url::Url::parse(&host.local_url)?
            .port()
            .ok_or_else(|| anyhow::anyhow!("host port missing"))?;
        if start.tunnel {
            let home = home
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("a tunnel needs HOME"))?;
            let (provider, grace) = tunnel::configured(Some(home), spawn)?
                .ok_or_else(|| anyhow::anyhow!("no remote tunnel configured"))?;
            let mut setup = tunnel::Start {
                provider,
                grace,
                abort: stopped.clone(),
                ask: std::sync::Arc::new(dns::Net::default()),
            };
            active_tunnel = Some(tunnel::Tunnel::up(&mut setup, home, port, &host.nonce).await?);
            host.set_public_url(&active_tunnel.as_ref().unwrap().url)?;
        }
        write_line(&Ready {
            local_url: &host.local_url,
            connector_url: &host.connector_url,
            credential: &host.credential,
            admin_credential: &host.admin_credential,
            public_url: active_tunnel.as_ref().map(|tunnel| tunnel.url.as_str()),
        })?;
        tell_owner(&host.door, stopped.clone(), Arc::new(write_line)).await
    }
    .await;
    if let Some(tunnel) = active_tunnel {
        tunnel.stop().await;
    }
    host.stop().await;
    outcome
}

/// Refresh `door` on every write to its sessions store, and once more
/// after arming: a write between the door's first read and the watch
/// would otherwise go unheard. A lost watch blinds the door
/// ([`crate::door::Door::blind`]): a session another host revokes after
/// it could stay open here until it expires.
pub fn watch_sessions(
    store: &dyn StoreWatch,
    home: &std::path::Path,
    door: std::sync::Arc<crate::door::Door>,
) -> anyhow::Result<Box<dyn Send>> {
    let refreshed = door.clone();
    let guard = store.watch(
        &crate::door::sessions_path(home),
        Box::new(move |event| match event {
            StoreEvent::Changed => refreshed.refresh(),
            StoreEvent::Lost(why) => refreshed.blind(&format!(
                "the sessions store's watch failed ({why}), so another host's revocation \
                 cannot reach this one"
            )),
        }),
    )?;
    door.refresh();
    Ok(guard)
}

type WriteUpdate = Arc<dyn Fn(&Update) -> anyhow::Result<()> + Send + Sync>;

/// Write an [`Update`] through `write` now and on each change of what
/// `door` would have its owner told, until `stopped`.
async fn tell_owner(
    door: &crate::door::Door,
    mut stopped: tokio::sync::watch::Receiver<bool>,
    write: WriteUpdate,
) -> anyhow::Result<()> {
    let mut signed_out = door.watch_signed_out();
    loop {
        let notice = signed_out
            .borrow_and_update()
            .as_ref()
            .map(ToString::to_string);
        let write = write.clone();
        tokio::task::spawn_blocking(move || write(&Update { notice })).await??;
        tokio::select! {
            _ = stopped.wait_for(|stop| *stop) => return Ok(()),
            changed = signed_out.changed() => if changed.is_err() { return Ok(()) },
        }
    }
}

fn write_line(value: &impl Serialize) -> anyhow::Result<()> {
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, value)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The owner hears the notice as the host starts and hears it end
    /// when a browser signs in through another door on the same home,
    /// once the store's watch refreshes this one.
    #[tokio::test]
    async fn the_owner_hears_the_notice_end_at_a_sign_in_elsewhere() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".clank")).unwrap();
        let elsewhere = crate::door::tests::door_at(home.path());
        elsewhere.open_session("token").unwrap();
        std::fs::remove_file(home.path().join(".clank/remote-token")).unwrap();
        let door = Arc::new(crate::door::tests::door_at(home.path()));
        let lines = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
        let heard = lines.clone();
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let (said, mut saying) = tokio::sync::watch::channel(0usize);
        let telling = {
            let door = door.clone();
            tokio::spawn(async move {
                tell_owner(
                    &door,
                    stopped,
                    Arc::new(move |update| {
                        let mut lines = heard.lock().unwrap();
                        lines.push(serde_json::to_value(update)?);
                        said.send_replace(lines.len());
                        Ok(())
                    }),
                )
                .await
            })
        };
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            saying.wait_for(|n| *n == 1),
        )
        .await
        .expect("told")
        .unwrap();
        let first = lines.lock().unwrap()[0]["notice"].clone();
        assert!(
            first
                .as_str()
                .is_some_and(|n| n.contains("clank remote link")),
            "{first}"
        );

        let token = elsewhere.token().unwrap();
        assert!(elsewhere.open_session_for_token(&token).unwrap().is_some());
        door.refresh();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            saying.wait_for(|n| *n == 2),
        )
        .await
        .expect("told")
        .unwrap();
        assert_eq!(lines.lock().unwrap()[1]["notice"], serde_json::Value::Null);
        stop.send(true).unwrap();
        telling.await.unwrap().unwrap();
    }
}
