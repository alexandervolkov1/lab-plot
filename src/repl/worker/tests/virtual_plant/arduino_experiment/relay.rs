use std::{
    io::{BufRead, BufReader, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
};

use serde_json::{Value, json};

use super::SAMPLE;

#[derive(Default)]
struct State {
    requests: Vec<Value>,
    drop_action: Option<&'static str>,
    drop_id: Option<u64>,
    withheld: Option<Value>,
    fail_sample_read: bool,
}

/// Forward TCP to the real virtual server. Inject only a read error or a
/// lost reply after the server has already executed the chosen mutation.
pub(super) struct Relay {
    pub address: String,
    state: Arc<Mutex<State>>,
}

impl Relay {
    pub fn start(upstream: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let state = Arc::new(Mutex::new(State::default()));
        let server_state = state.clone();
        let upstream = upstream.to_owned();
        thread::spawn(move || {
            let (mut client, _) = listener.accept().unwrap();
            let mut server = TcpStream::connect(upstream).unwrap();
            let from_client = BufReader::new(client.try_clone().unwrap());
            let from_server = BufReader::new(server.try_clone().unwrap());
            thread::scope(|scope| {
                let request_state = server_state.clone();
                scope.spawn(move || {
                    for line in from_client.lines().map_while(Result::ok) {
                        let request: Value = serde_json::from_str(&line).unwrap();
                        {
                            let mut state = request_state.lock().unwrap();
                            if state.drop_action.is_some()
                                && request["command"]["action"].as_str() == state.drop_action
                            {
                                state.drop_id = request["id"].as_u64();
                                state.drop_action = None;
                            }
                            state.requests.push(request);
                        }
                        if writeln!(server, "{line}").is_err() {
                            break;
                        }
                    }
                    let _ = server.shutdown(Shutdown::Both);
                });
                for line in from_server.lines().map_while(Result::ok) {
                    let mut reply: Value = serde_json::from_str(&line).unwrap();
                    let line = {
                        let mut state = server_state.lock().unwrap();
                        if state.drop_id.is_some() && reply["id"].as_u64() == state.drop_id {
                            state.withheld = Some(reply);
                            break;
                        }
                        if state.fail_sample_read
                            && reply["event"] == "measurement"
                            && reply["key"] == SAMPLE
                        {
                            state.fail_sample_read = false;
                            reply = json!({
                                "event": "measurement",
                                "status": "error",
                                "key": SAMPLE,
                                "error": "injected sample read error",
                                "completed_at_unix_ms": reply["completed_at_unix_ms"],
                            });
                            reply.to_string()
                        } else {
                            line
                        }
                    };
                    if writeln!(client, "{line}").is_err() {
                        break;
                    }
                }
                let _ = client.shutdown(Shutdown::Both);
            });
        });
        Self { address, state }
    }

    pub fn fail_sample_read(&self) {
        self.state.lock().unwrap().fail_sample_read = true;
    }

    pub fn drop_reply(&self, action: &'static str) {
        self.state.lock().unwrap().drop_action = Some(action);
    }

    pub fn requests(&self) -> Vec<Value> {
        self.state.lock().unwrap().requests.clone()
    }

    pub fn assert_acknowledged_once(&self, action: &str) {
        let state = self.state.lock().unwrap();
        assert_eq!(state.withheld.as_ref().unwrap()["status"], "ok");
        assert_eq!(
            state
                .requests
                .iter()
                .filter(|r| r["command"]["action"] == action)
                .count(),
            1
        );
    }
}
