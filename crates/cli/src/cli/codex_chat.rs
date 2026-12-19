//! Submit remote chat directly to a live Codex TUI's app-server thread.
//!
//! Codex's synchronous Stop hook leaves a turn in progress even after
//! its final answer. Terminal Enter queues behind that hook. The
//! app-server gives us the last turn's phase, so we can interrupt only
//! a turn that has already produced its final answer, then start the
//! user's next turn. An actual working turn receives a steer instead.

use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};

use super::open_zellij::PaneWrite;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{Message, WebSocket, client};

type Socket = WebSocket<UnixStream>;

fn control_socket() -> Option<PathBuf> {
    use crate::cli::setup::named;
    let var = |name| named(clank_core::Tool::Codex, name, std::env::var_os(name));
    let home = var("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|home| PathBuf::from(home).join(".codex")))?;
    Some(home.join("app-server-control/app-server-control.sock"))
}

fn connect() -> Option<Socket> {
    let stream = UnixStream::connect(control_socket()?).ok()?;
    let timeout = Some(Duration::from_secs(3));
    stream.set_read_timeout(timeout).ok()?;
    stream.set_write_timeout(timeout).ok()?;
    client("ws://localhost/", stream)
        .ok()
        .map(|(socket, _)| socket)
}

struct Rpc {
    socket: Socket,
    next_id: u64,
}

impl Rpc {
    fn call(&mut self, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.socket
            .send(Message::Text(
                json!({"id": id, "method": method, "params": params})
                    .to_string()
                    .into(),
            ))
            .with_context(|| format!("sending Codex {method}"))?;
        loop {
            let frame = self
                .socket
                .read()
                .with_context(|| format!("reading Codex {method}"))?;
            let Message::Text(text) = frame else { continue };
            let reply: Value = serde_json::from_str(&text)?;
            if reply.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = reply.get("error") {
                bail!("Codex {method}: {error}");
            }
            return reply
                .get("result")
                .cloned()
                .ok_or_else(|| anyhow!("Codex {method} returned no result"));
        }
    }

    fn notify(&mut self, method: &str, params: Value) -> anyhow::Result<()> {
        self.socket.send(Message::Text(
            json!({"method": method, "params": params})
                .to_string()
                .into(),
        ))?;
        Ok(())
    }

    fn latest_turn(&mut self, thread: &str) -> anyhow::Result<Option<Value>> {
        let result = self.call(
            "thread/turns/list",
            json!({"threadId": thread, "limit": 1, "sortDirection": "desc", "itemsView": "summary"}),
        )?;
        Ok(result
            .get("data")
            .and_then(Value::as_array)
            .and_then(|turns| turns.first())
            .cloned())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Route {
    Start,
    Steer(String),
    Release(String),
}

fn route(last: Option<&Value>) -> anyhow::Result<Route> {
    let Some(turn) = last else {
        return Ok(Route::Start);
    };
    if turn.get("status").and_then(Value::as_str) != Some("inProgress") {
        return Ok(Route::Start);
    }
    let id = turn
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("Codex active turn has no id"))?
        .to_owned();
    let finished_answer = turn
        .get("items")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                item.get("type").and_then(Value::as_str) == Some("agentMessage")
                    && item.get("phase").and_then(Value::as_str) == Some("final_answer")
            })
        });
    Ok(if finished_answer {
        Route::Release(id)
    } else {
        Route::Steer(id)
    })
}

/// Hand the person's words that `input` carries from the remote to
/// `thread`. True when the app-server accepted the message. False when
/// this Codex installation has no reachable local app-server, so the
/// caller should use the terminal fallback. A failure before the first
/// mutation is `NotStarted`; from it on, `Unknown`, never a fallback that
/// could send the message twice.
pub(crate) fn send(
    thread: &str,
    text: &super::pane_input::Admitted,
    input: &crate::upgrade::RemoteInput,
) -> Result<bool, PaneWrite> {
    send_on(thread, text, input, reach, mutate)
}

fn send_on<C>(
    thread: &str,
    text: &super::pane_input::Admitted,
    _input: &crate::upgrade::RemoteInput,
    reach: impl FnOnce(&str) -> anyhow::Result<Option<(C, Route)>>,
    mutate: impl FnOnce(&mut C, &str, &str, Route) -> anyhow::Result<()>,
) -> Result<bool, PaneWrite> {
    let text = text.as_str();
    if text.is_empty() {
        return Ok(true);
    }
    let Some((mut rpc, route)) =
        reach(thread).map_err(|e| PaneWrite::NotStarted(format!("{e:#}")))?
    else {
        return Ok(false);
    };
    mutate(&mut rpc, thread, text, route).map_err(|e| PaneWrite::Unknown(format!("{e:#}")))?;
    Ok(true)
}

/// The thread's app-server and the route a message takes there, read
/// without changing anything; `None` when it cannot take the message.
fn reach(thread: &str) -> anyhow::Result<Option<(Rpc, Route)>> {
    let Some(socket) = connect() else {
        return Ok(None);
    };
    let mut rpc = Rpc { socket, next_id: 1 };
    if rpc
        .call(
            "initialize",
            json!({
                "clientInfo": {"name": "clank", "title": "Clank", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"experimentalApi": true}
            }),
        )
        .is_err()
    {
        return Ok(None);
    }
    rpc.notify("initialized", json!({}))?;
    // A control socket can belong to a different app-server than the
    // pane's TUI. Never load a persisted thread into that other server.
    let loaded = match rpc.call("thread/loaded/list", json!({})) {
        Ok(loaded) => loaded,
        Err(_) => return Ok(None),
    };
    if !loaded
        .get("data")
        .and_then(Value::as_array)
        .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(thread)))
    {
        return Ok(None);
    }
    let last = match rpc.latest_turn(thread) {
        Ok(last) => last,
        Err(_) => return Ok(None),
    };
    let route = route(last.as_ref())?;
    Ok(Some((rpc, route)))
}

fn mutate(rpc: &mut Rpc, thread: &str, text: &str, route: Route) -> anyhow::Result<()> {
    let input = json!([{"type": "text", "text": text}]);
    match route {
        Route::Start => {
            rpc.call("turn/start", json!({"threadId": thread, "input": input}))?;
        }
        Route::Steer(turn) => {
            rpc.call(
                "turn/steer",
                json!({"threadId": thread, "input": input, "expectedTurnId": turn}),
            )?;
        }
        Route::Release(turn) => {
            rpc.call(
                "turn/interrupt",
                json!({"threadId": thread, "turnId": turn}),
            )?;
            // The interrupt RPC acknowledges a request, not the
            // completed turn. Starting immediately can silently attach
            // the prompt to the turn being cancelled.
            let mut released = false;
            let waiting_since = std::time::Instant::now();
            while waiting_since.elapsed() < Duration::from_secs(3) {
                if rpc.latest_turn(thread)?.as_ref().is_some_and(|last| {
                    last.get("id").and_then(Value::as_str) == Some(turn.as_str())
                        && last.get("status").and_then(Value::as_str) != Some("inProgress")
                }) {
                    released = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if !released {
                bail!("Codex did not release its completed Stop-hook turn; prompt was not sent");
            }
            rpc.call("turn/start", json!({"threadId": thread, "input": input}))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing was sent while only reads failed, so the remote may say so;
    /// once a mutation was asked for, its failure leaves the message's fate
    /// unknown and nothing falls back to typing it again.
    #[test]
    fn a_failure_is_a_refusal_only_before_the_first_mutation() {
        let text = super::super::pane_input::Admitted::new("hello");
        let input = crate::upgrade::Authority::unwatched()
            .remote_input()
            .unwrap();
        let unreached = send_on(
            "t",
            &text,
            &input,
            |_| -> anyhow::Result<Option<((), Route)>> { bail!("Codex active turn has no id") },
            |_, _, _, _| panic!("nothing is mutated after a failed read"),
        );
        assert!(
            matches!(&unreached, Err(PaneWrite::NotStarted(why)) if why.contains("no id")),
            "{unreached:?}"
        );
        assert!(matches!(
            send_on(
                "t",
                &text,
                &input,
                |_| Ok(None::<((), Route)>),
                |_, _, _, _| panic!("unreached")
            ),
            Ok(false)
        ));
        let lost = send_on(
            "t",
            &text,
            &input,
            |_| Ok(Some(((), Route::Start))),
            |_, _, _, _| bail!("reading Codex turn/start: timed out"),
        );
        assert!(
            matches!(&lost, Err(PaneWrite::Unknown(why)) if why.contains("turn/start")),
            "{lost:?}"
        );
        assert!(matches!(
            send_on(
                "t",
                &text,
                &input,
                |_| Ok(Some(((), Route::Start))),
                |_, _, _, _| Ok(())
            ),
            Ok(true)
        ));
    }

    /// On a replaced build kept up for its remote, the person's words
    /// still reach Codex's app-server under the remote input they came
    /// with.
    #[test]
    fn a_host_kept_up_for_its_remote_hands_its_input_to_codex() {
        use crate::upgrade::tests::{AsProcess, Installed};
        use crate::upgrade::{Hosting, Mover};
        let installed = Installed::current();
        let authority = installed.authority();
        let _as = AsProcess::of(&authority);
        installed.replace(1);
        Mover::new(authority.clone()).pass(Hosting::Remote, |_| panic!("it was replaced"));
        let input = crate::upgrade::remote_input().unwrap();
        let text = super::super::pane_input::Admitted::new("carry on");
        let mut started = None;
        let sent = send_on(
            "thread-0001",
            &text,
            &input,
            |_| Ok(Some(((), Route::Start))),
            |_, thread, text, route| {
                started = Some((thread.to_string(), text.to_string(), route));
                Ok(())
            },
        );
        assert!(matches!(sent, Ok(true)), "{sent:?}");
        assert_eq!(
            started,
            Some(("thread-0001".into(), "carry on".into(), Route::Start))
        );
    }

    #[test]
    fn a_final_answer_in_an_active_turn_is_safe_to_release() {
        let last = json!({"id":"old", "status":"inProgress", "items":[
            {"type":"userMessage"}, {"type":"agentMessage", "phase":"final_answer"}
        ]});
        assert_eq!(route(Some(&last)).unwrap(), Route::Release("old".into()));
    }

    #[test]
    fn an_unfinished_turn_is_steered_and_an_idle_thread_is_started() {
        let working = json!({"id":"current", "status":"inProgress", "items":[
            {"type":"agentMessage", "phase":"commentary"}
        ]});
        assert_eq!(
            route(Some(&working)).unwrap(),
            Route::Steer("current".into())
        );
        assert_eq!(route(None).unwrap(), Route::Start);
        assert_eq!(
            route(Some(&json!({"status":"completed"}))).unwrap(),
            Route::Start
        );
    }
}
