//! One bounded ACP exchange with a helper clank starts itself: newline
//! JSON-RPC over its stdio, `initialize` and then at most one request. The
//! helper runs in a group of its own, which is killed when the exchange
//! ends, however it ends.

use std::time::Duration;

use anyhow::Context;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const OUTPUT_CAP: usize = 1024 * 1024;

/// How an exchange failed, by whether its request could have acted.
pub(crate) enum Failed {
    /// The request was never written: the helper did not start, or did
    /// not get through `initialize`.
    Unsent(anyhow::Error),
    /// The request was written, and its answer is not known.
    Sent(anyhow::Error),
    /// The request was answered with this JSON-RPC `error` object.
    Rejected(anyhow::Error, Value),
}

impl Failed {
    pub(crate) fn into_error(self) -> anyhow::Error {
        match self {
            Failed::Unsent(e) | Failed::Sent(e) | Failed::Rejected(e, _) => e,
        }
    }
}

/// `initialize` the helper `spec` starts, check its answer with
/// `accept`, then send `request` and answer its result; with no request,
/// answer `initialize`'s. `name` names the helper in errors. The exchange
/// owns `spec`'s standard streams and process group.
pub(crate) async fn exchange(
    name: &str,
    spec: crate::proc_run::Spec,
    initialize: Value,
    accept: impl FnOnce(&Value) -> anyhow::Result<()>,
    request: Option<(&str, Value)>,
    budget: Duration,
) -> Result<Value, Failed> {
    use crate::proc_run::{Group, Out, Stdin};
    let program = spec.get_program().to_string_lossy().into_owned();
    let spec = spec
        .stdin(Stdin::Piped)
        .stdout(Out::Piped)
        .stderr(Out::Piped)
        .group(Group::New);
    let mut child = crate::proc_run::start(spec)
        .with_context(|| format!("starting {name} ACP with `{program}`"))
        .map_err(Failed::Unsent)?;
    let mut input = child.take_stdin_async().expect("piped above");
    let mut output = BufReader::new(child.take_stdout_async().expect("piped above"));
    let mut error = child.take_stderr_async().expect("piped above");
    let mut tail = super::wait::RingTail::new(4096);
    let mut total = 0;
    let mut sent = false;
    let result = tokio::time::timeout(budget, async {
        let conversation = async {
            let init = call(
                name,
                &mut input,
                &mut output,
                &mut total,
                1,
                "initialize",
                initialize,
            )
            .await
            .map_err(|s| Step::Unanswered(s.into_error()))?;
            if init.get("protocolVersion").and_then(Value::as_u64) != Some(1) {
                return Err(Step::Unanswered(anyhow::anyhow!(
                    "unsupported {name} ACP protocol version"
                )));
            }
            accept(&init).map_err(Step::Unanswered)?;
            match request {
                Some((method, params)) => {
                    sent = true;
                    call(name, &mut input, &mut output, &mut total, 2, method, params).await
                }
                None => Ok(init),
            }
        };
        let errors = async {
            let mut buf = [0; 4096];
            loop {
                let n = error.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                tail.push(&buf[..n]);
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::pin!(conversation, errors);
        // Drain stderr while talking. No spawned reader can outlive this call.
        tokio::select! {
            result = &mut conversation => result,
            drained = &mut errors => {
                drained.map_err(Step::Unanswered)?;
                conversation.await
            },
        }
    })
    .await;
    let reaped = child.terminate_async(Duration::from_millis(200)).await;
    let stderr = tail.into_string();
    let failed = |e: anyhow::Error| {
        e.context(format!(
            "{name} ACP preparation failed; stderr (last 4096 bytes): {stderr}"
        ))
    };
    let value = match result {
        Ok(Ok(value)) => value,
        Ok(Err(Step::Rejected(e, error))) => return Err(Failed::Rejected(failed(e), error)),
        Ok(Err(Step::Unanswered(e))) if !sent => return Err(Failed::Unsent(failed(e))),
        Ok(Err(Step::Unanswered(e))) => return Err(Failed::Sent(failed(e))),
        Err(_) => {
            let e = failed(anyhow::anyhow!(
                "{name} ACP preparation timed out after {budget:?}"
            ));
            return Err(if sent {
                Failed::Sent(e)
            } else {
                Failed::Unsent(e)
            });
        }
    };
    if !reaped {
        let e = anyhow::anyhow!("{name} ACP helper could not be reaped within cleanup deadline");
        return Err(if sent {
            Failed::Sent(e)
        } else {
            Failed::Unsent(e)
        });
    }
    Ok(value)
}

enum Step {
    Unanswered(anyhow::Error),
    Rejected(anyhow::Error, Value),
}

impl Step {
    fn into_error(self) -> anyhow::Error {
        match self {
            Step::Unanswered(e) | Step::Rejected(e, _) => e,
        }
    }
}

impl From<std::io::Error> for Step {
    fn from(e: std::io::Error) -> Self {
        Step::Unanswered(e.into())
    }
}

async fn call<W: tokio::io::AsyncWrite + Unpin, R: tokio::io::AsyncBufRead + Unpin>(
    name: &str,
    input: &mut W,
    output: &mut R,
    total: &mut usize,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value, Step> {
    let unanswered = |e: anyhow::Error| Step::Unanswered(e);
    let mut bytes =
        serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .map_err(|e| unanswered(e.into()))?;
    bytes.push(b'\n');
    input.write_all(&bytes).await?;
    input.flush().await?;
    loop {
        let mut line = Vec::new();
        loop {
            let buf = output.fill_buf().await?;
            if buf.is_empty() {
                return Err(unanswered(anyhow::anyhow!(
                    "{name} ACP ended before answering `{method}`"
                )));
            }
            let n = buf
                .iter()
                .position(|b| *b == b'\n')
                .map(|i| i + 1)
                .unwrap_or(buf.len());
            if *total + n > OUTPUT_CAP {
                return Err(unanswered(anyhow::anyhow!(
                    "{name} ACP output exceeds {OUTPUT_CAP} bytes"
                )));
            }
            *total += n;
            line.extend_from_slice(&buf[..n]);
            output.consume(n);
            if line.last() == Some(&b'\n') {
                break;
            }
        }
        let reply: Value = serde_json::from_slice(&line)
            .with_context(|| format!("{name} ACP emitted malformed JSON"))
            .map_err(unanswered)?;
        if reply.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(unanswered(anyhow::anyhow!("invalid {name} ACP envelope")));
        }
        if reply.get("id").is_none() {
            continue;
        } // notifications are bounded too
        if reply.get("id").and_then(Value::as_u64) != Some(id) {
            return Err(unanswered(anyhow::anyhow!(
                "{name} ACP answered the wrong request"
            )));
        }
        if let Some(error) = reply.get("error") {
            return Err(Step::Rejected(
                anyhow::anyhow!("{name} ACP `{method}` rejected: {error}"),
                error.clone(),
            ));
        }
        return reply
            .get("result")
            .cloned()
            .with_context(|| format!("{name} ACP reply has no result"))
            .map_err(unanswered);
    }
}
