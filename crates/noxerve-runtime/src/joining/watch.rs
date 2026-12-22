//! A worker in limbo watches, through a member among its addresses, the
//! start that admitted it (protocol.md, section 9.7).

use super::*;

/// Asks the worker at `addr` to say once `start` leaves its view, and
/// gives what ends the watch: [`Answer::Gone`], a refusal, or nothing, as
/// when the link closes. It waits on the link alone, however long.
pub(crate) async fn watch(config: &Config, addr: &str, start: Start) -> Answer {
    let parsed: LinkAddr = match addr.parse() {
        Ok(parsed) => parsed,
        Err(e) => return Answer::None(format!("{e}")),
    };
    let conn = match config.driver.dial(&parsed).await {
        Ok(conn) => conn,
        Err(DialError::Link(e)) => return Answer::None(e.to_string()),
        Err(DialError::Timeout) => return Answer::None("the link did not open".into()),
    };
    if conn.peer_id() == config.peer {
        return Answer::None("this is its own address".into());
    }
    for frame in [
        Frame::Hello(config.hello.clone()),
        Frame::WatchStart(wire::WatchStart { id: 1, start }),
    ] {
        let sent = match wire::encode(&frame) {
            Ok(bytes) => conn.send(bytes).await.map_err(|e| e.to_string()),
            Err(f) => Err(f.message),
        };
        if let Err(why) = sent {
            return Answer::None(why);
        }
    }
    let mut from = None;
    let answer = loop {
        match next_answer(config, &*conn, &mut from).await {
            Ok(answer @ (Answer::Gone | Answer::Refused(_))) => break answer,
            Ok(_) => {}
            Err(e) => break Answer::None(e.why),
        }
    };
    conn.abort();
    answer
}
