//! An SMTP sink in the process, for tests: it records each message that a client sends.
//!
//! No wait here has a time bound: a count or a gate is a `tokio::sync::watch`, and the caller wraps a wait in its own
//! guard.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tokio_rustls::TlsAcceptor;

/// The longest line that a client can send.
const MAX_LINE: usize = 4096;
/// The most data bytes of one message.
const MAX_MESSAGE: usize = 4 * 1024 * 1024;

/// How the sink acts.
#[derive(Clone, Default)]
pub struct SinkOptions {
    /// The TLS config of STARTTLS (and of implicit TLS); `None`: no TLS.
    pub tls: Option<Arc<rustls::ServerConfig>>,
    /// TLS from the first byte (port 465 style); needs `tls`.
    pub implicit_tls: bool,
    /// EHLO names STARTTLS (when `tls` is set and the session is plain).
    pub offer_starttls: bool,
    /// The one user and password that `AUTH PLAIN` and `AUTH LOGIN` take; `None`: EHLO names no AUTH.
    pub auth: Option<(String, String)>,
    /// The reply code to each `RCPT TO` (else 250).
    pub refuse_rcpt: Option<u16>,
    /// The `RCPT TO` addresses that get their own refusal; checked before `refuse_rcpt`.
    pub refuse_rcpt_to: Vec<RcptRefusal>,
    /// The reply code to `MAIL FROM` (else 250).
    pub refuse_mail: Option<u16>,
    /// The reply code to the end of `DATA` (else 250).
    pub refuse_data: Option<u16>,
    /// Each session is counted, then the sink sends nothing (not even the greeting) until the client closes.
    pub silent: bool,
    /// After the line `.` of the data the sink closes the socket with no reply, and takes no message.
    pub close_after_dot: bool,
    /// The reply code to the `DATA` command itself, in place of 354; the data is then not read.
    pub data_reply: Option<u16>,
    /// `QUIT` gets no reply: the sink reads and drops the input until the client closes.
    pub stall_quit: bool,
    /// The code of the greeting, in place of 220. The session then answers only `QUIT`.
    pub greeting: Option<u16>,
    /// The reply code to each `AUTH`, in place of the check of the user and password.
    pub auth_reply: Option<u16>,
}

/// The refusal of one `RCPT TO` address: the reply is `"{code} {text}"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RcptRefusal {
    /// The address; compared in ASCII lower case.
    pub address: String,
    /// The reply code.
    pub code: u16,
    /// The text after the code.
    pub text: String,
}

/// One message that the sink took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SunkMessage {
    /// The `MAIL FROM` address.
    pub from: String,
    /// The `RCPT TO` addresses.
    pub to: Vec<String>,
    /// The data, with the dot-stuffing removed.
    pub data: String,
    /// Whether the session was in TLS.
    pub tls: bool,
    /// The user and password of a good `AUTH`.
    pub auth: Option<(String, String)>,
}

/// One step of a session, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SinkEvent {
    /// A client connected.
    Connected,
    /// `EHLO` or `HELO`.
    Ehlo,
    /// `STARTTLS`.
    StartTls,
    /// A good `AUTH`.
    Auth,
    /// `MAIL FROM`.
    MailFrom,
    /// `RCPT TO`.
    RcptTo,
    /// `DATA`.
    Data,
    /// `QUIT`.
    Quit,
    /// The session ended.
    Closed,
}

/// The gate before the answer to the end of `DATA`.
#[derive(Clone, Copy, Default)]
struct Gate {
    held: bool,
    /// How many held sessions `release` let go on.
    permits: usize,
}

/// The state that all sessions share.
struct Shared {
    options: SinkOptions,
    messages: Mutex<Vec<SunkMessage>>,
    events: Mutex<Vec<SinkEvent>>,
    /// Each `RCPT TO` of each session with its reply code, in order.
    rcpts: Mutex<Vec<(String, u16)>>,
    /// The count of messages that were taken.
    taken: watch::Sender<usize>,
    open: Mutex<usize>,
    /// The most sessions that were open at one time.
    most: watch::Sender<usize>,
    /// The count of sessions that ended.
    ended: watch::Sender<usize>,
    /// The count of `QUIT` commands of all sessions.
    quits: watch::Sender<usize>,
    /// The count of sessions that waited at the gate (with a whole message read).
    held: watch::Sender<usize>,
    gate: watch::Sender<Gate>,
    /// A user and password that `set_auth` put in place of `options.auth`.
    auth: Mutex<Option<(String, String)>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("the state of the sink")
}

impl Shared {
    fn event(&self, event: SinkEvent) {
        locked(&self.events).push(event);
    }

    fn session_opened(&self) {
        let mut open = locked(&self.open);
        *open += 1;
        let now = *open;
        self.most.send_if_modified(|most| {
            let more = now > *most;
            if more {
                *most = now;
            }
            more
        });
    }

    fn session_closed(&self) {
        *locked(&self.open) -= 1;
        self.ended.send_modify(|ended| *ended += 1);
    }

    fn take(&self, message: SunkMessage) {
        locked(&self.messages).push(message);
        self.taken.send_modify(|count| *count += 1);
    }

    /// Returns when the gate lets this session answer: at once when it is not held, else when `release` or `open`.
    async fn pass_gate(&self) {
        let mut changes = self.gate.subscribe();
        let mut counted = false;
        loop {
            let mut passed = false;
            self.gate.send_if_modified(|gate| {
                if !gate.held {
                    passed = true;
                    false
                } else if gate.permits > 0 {
                    gate.permits -= 1;
                    passed = true;
                    true
                } else {
                    false
                }
            });
            if passed {
                return;
            }
            if !counted {
                counted = true;
                self.held.send_modify(|held| *held += 1);
            }
            if changes.changed().await.is_err() {
                return;
            }
        }
    }
}

/// The sink: a listener task on `127.0.0.1`, which serves each client in a task of its own.
pub struct SmtpSink {
    port: u16,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl SmtpSink {
    /// Binds `127.0.0.1:0` and serves until the drop.
    ///
    /// # Errors
    /// The error of the bind.
    pub async fn start(options: SinkOptions) -> io::Result<SmtpSink> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            options,
            messages: Mutex::new(Vec::new()),
            events: Mutex::new(Vec::new()),
            rcpts: Mutex::new(Vec::new()),
            taken: watch::channel(0).0,
            open: Mutex::new(0),
            most: watch::channel(0).0,
            ended: watch::channel(0).0,
            quits: watch::channel(0).0,
            held: watch::channel(0).0,
            gate: watch::channel(Gate::default()).0,
            auth: Mutex::new(None),
        });
        let task = ferrobase_spawn::spawn(accept_loop(listener, shared.clone()));
        Ok(SmtpSink { port, shared, task })
    }

    /// The port of the listener.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// From now on the sink takes this user and password (a server whose password was changed).
    pub fn set_auth(&self, user: &str, password: &str) {
        *locked(&self.shared.auth) = Some((user.to_owned(), password.to_owned()));
    }

    /// The messages that the sink took, in order.
    pub fn messages(&self) -> Vec<SunkMessage> {
        locked(&self.shared.messages).clone()
    }

    /// The events of all sessions, in the order that they happened.
    pub fn events(&self) -> Vec<SinkEvent> {
        locked(&self.shared.events).clone()
    }

    /// Each `RCPT TO` address of each session, in order, with the code of its reply.
    pub fn rcpt_replies(&self) -> Vec<(String, u16)> {
        locked(&self.shared.rcpts).clone()
    }

    /// Ends when the sink has taken `count` messages.
    pub async fn messages_reach(&self, count: usize) {
        // The sink owns the sender, so the wait ends by the count and never by a closed channel.
        let _ = self.shared.taken.subscribe().wait_for(|taken| *taken >= count).await;
    }

    /// From now on each session waits before it answers the end of `DATA`, until `release` (one session) or `open`.
    pub fn hold(&self) {
        self.shared.gate.send_modify(|gate| gate.held = true);
    }

    /// Lets one waiting session (or the next one that arrives) go on.
    pub fn release(&self) {
        self.shared.gate.send_modify(|gate| gate.permits += 1);
    }

    /// Lets every session go on, now and later.
    pub fn open(&self) {
        self.shared.gate.send_modify(|gate| *gate = Gate::default());
    }

    /// Ends when `count` sessions are open at one time; the most at one time so far.
    pub async fn sessions_reach(&self, count: usize) {
        let _ = self.shared.most.subscribe().wait_for(|most| *most >= count).await;
    }

    /// Ends when `count` sessions have sat at the gate, each with a whole message read.
    pub async fn held_reach(&self, count: usize) {
        let _ = self.shared.held.subscribe().wait_for(|held| *held >= count).await;
    }

    /// Ends when the sink has had `count` `QUIT` commands.
    pub async fn quits_reach(&self, count: usize) {
        let _ = self.shared.quits.subscribe().wait_for(|quits| *quits >= count).await;
    }

    /// Ends when `count` sessions have ended (the client closed the socket).
    pub async fn sessions_end(&self, count: usize) {
        let _ = self.shared.ended.subscribe().wait_for(|ended| *ended >= count).await;
    }

    /// The most sessions that were open at one time.
    pub fn max_sessions(&self) -> usize {
        *self.shared.most.borrow()
    }
}

impl Drop for SmtpSink {
    fn drop(&mut self) {
        // The listener task owns the `JoinSet` of the sessions: the abort drops it and ends them all.
        self.task.abort();
    }
}

async fn accept_loop(listener: TcpListener, shared: Arc<Shared>) {
    let mut sessions = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { return };
                ferrobase_spawn::spawn_in(&mut sessions, serve(stream, shared.clone()));
            }
            Some(_) = sessions.join_next(), if !sessions.is_empty() => {}
        }
    }
}

async fn serve(stream: TcpStream, shared: Arc<Shared>) {
    shared.session_opened();
    shared.event(SinkEvent::Connected);
    let mut session = Session::new(stream, shared.clone());
    // An error here is a client that went away or sent bad bytes: the session ends, and the sink has nothing to say.
    let _ = session.run().await;
    shared.event(SinkEvent::Closed);
    shared.session_closed();
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

enum Line {
    Text(String),
    Eof,
    TooLong,
}

/// One line without its line end, at most `limit` bytes.
async fn read_line<R: AsyncBufRead + Unpin>(reader: &mut R, limit: usize) -> io::Result<Line> {
    let mut line = Vec::new();
    loop {
        let buffered = reader.fill_buf().await?;
        if buffered.is_empty() {
            return Ok(Line::Eof);
        }
        if let Some(end) = buffered.iter().position(|byte| *byte == b'\n') {
            line.extend_from_slice(&buffered[..end]);
            reader.consume(end + 1);
            break;
        }
        let all = buffered.len();
        line.extend_from_slice(buffered);
        reader.consume(all);
        if line.len() > limit {
            return Ok(Line::TooLong);
        }
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    if line.len() > limit {
        return Ok(Line::TooLong);
    }
    Ok(Line::Text(String::from_utf8_lossy(&line).into_owned()))
}

/// The address inside `<…>` after `keyword` (`FROM:` or `TO:`).
fn path_after(line: &str, keyword: &str) -> Option<String> {
    let rest = line.get(keyword.len()..)?.trim_start();
    let inner = rest.strip_prefix('<')?;
    let (address, _parameters) = inner.split_once('>')?;
    Some(address.to_owned())
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut bits: u32 = 0;
    let mut count = 0;
    for byte in text.trim_end_matches('=').bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push(u8::try_from((bits >> count) & 0xff).ok()?);
        }
    }
    Some(out)
}

fn decode_text(text: &str) -> Option<String> {
    String::from_utf8(decode_base64(text)?).ok()
}

/// What the loop of a session does after a command.
#[derive(PartialEq, Eq)]
enum Next {
    Go,
    End,
}

struct Session {
    reader: BufReader<Box<dyn Stream>>,
    shared: Arc<Shared>,
    tls: bool,
    greeted: bool,
    auth: Option<(String, String)>,
    from: Option<String>,
    to: Vec<String>,
}

impl Session {
    fn new(stream: TcpStream, shared: Arc<Shared>) -> Session {
        Session { reader: BufReader::new(Box::new(stream)), shared, tls: false, greeted: false, auth: None, from: None, to: Vec::new() }
    }

    async fn run(&mut self) -> io::Result<()> {
        if self.shared.options.silent {
            // No greeting and no reply: the input is read and dropped until the client closes.
            tokio::io::copy(&mut self.reader, &mut tokio::io::sink()).await?;
            return Ok(());
        }
        if self.shared.options.implicit_tls {
            self.upgrade().await?;
        }
        if let Some(code) = self.shared.options.greeting {
            self.say(&format!("{code} no service")).await?;
            return self.refuse_until_quit().await;
        }
        self.say("220 sink").await?;
        while let Some(line) = self.next_line().await? {
            if self.command(&line).await? == Next::End {
                break;
            }
        }
        Ok(())
    }

    /// After a refused greeting: each command but `QUIT` gets `503`, and `QUIT` ends the session.
    async fn refuse_until_quit(&mut self) -> io::Result<()> {
        while let Some(line) = self.next_line().await? {
            if line.trim().eq_ignore_ascii_case("QUIT") {
                self.shared.event(SinkEvent::Quit);
                self.shared.quits.send_modify(|quits| *quits += 1);
                return self.say("221 bye").await;
            }
            self.say("503 no service").await?;
        }
        Ok(())
    }

    async fn say(&mut self, text: &str) -> io::Result<()> {
        self.reader.write_all(text.as_bytes()).await?;
        self.reader.write_all(b"\r\n").await?;
        self.reader.flush().await
    }

    /// The next line, or `None` at the end of the input. A line over the limit ends the session.
    async fn next_line(&mut self) -> io::Result<Option<String>> {
        match read_line(&mut self.reader, MAX_LINE).await? {
            Line::Text(text) => Ok(Some(text)),
            Line::Eof => Ok(None),
            Line::TooLong => {
                self.say("500 line too long").await?;
                Err(io::Error::other("line too long"))
            }
        }
    }

    /// The TLS handshake on the stream of the session; the session starts again.
    async fn upgrade(&mut self) -> io::Result<()> {
        let config = self.shared.options.tls.clone().ok_or_else(|| io::Error::other("the sink has no TLS config"))?;
        if !self.reader.buffer().is_empty() {
            return Err(io::Error::other("input before the TLS handshake"));
        }
        let idle: Box<dyn Stream> = Box::new(tokio::io::join(tokio::io::empty(), tokio::io::sink()));
        let plain = std::mem::replace(&mut self.reader, BufReader::new(idle)).into_inner();
        let secured = TlsAcceptor::from(config).accept(plain).await?;
        self.reader = BufReader::new(Box::new(secured));
        self.tls = true;
        self.greeted = false;
        self.auth = None;
        self.reset_transaction();
        Ok(())
    }

    fn reset_transaction(&mut self) {
        self.from = None;
        self.to.clear();
    }

    async fn command(&mut self, line: &str) -> io::Result<Next> {
        let upper = line.to_ascii_uppercase();
        let verb = upper.split_whitespace().next().unwrap_or("");
        match verb {
            "EHLO" | "HELO" => self.ehlo(verb == "EHLO").await?,
            "STARTTLS" => self.start_tls().await?,
            "AUTH" => self.authenticate(line.split_whitespace().skip(1).collect()).await?,
            "MAIL" if upper.starts_with("MAIL FROM:") => self.mail_from(line).await?,
            "RCPT" if upper.starts_with("RCPT TO:") => self.rcpt_to(line).await?,
            "DATA" => self.data().await?,
            "RSET" => {
                self.reset_transaction();
                self.say("250 ok").await?;
            }
            "NOOP" => self.say("250 ok").await?,
            "QUIT" => {
                self.shared.event(SinkEvent::Quit);
                self.shared.quits.send_modify(|quits| *quits += 1);
                if self.shared.options.stall_quit {
                    // No reply: the input is read and dropped until the client closes.
                    tokio::io::copy(&mut self.reader, &mut tokio::io::sink()).await?;
                    return Ok(Next::End);
                }
                self.say("221 bye").await?;
                return Ok(Next::End);
            }
            "" => self.say("500 empty command").await?,
            "MAIL" | "RCPT" => self.say("501 bad syntax").await?,
            _ => self.say("502 not implemented").await?,
        }
        Ok(Next::Go)
    }

    async fn ehlo(&mut self, extended: bool) -> io::Result<()> {
        self.shared.event(SinkEvent::Ehlo);
        self.greeted = true;
        self.reset_transaction();
        if !extended {
            return self.say("250 sink").await;
        }
        let options = &self.shared.options;
        let mut lines = vec!["250-sink"];
        if options.tls.is_some() && options.offer_starttls && !self.tls {
            lines.push("250-STARTTLS");
        }
        if options.auth.is_some() || locked(&self.shared.auth).is_some() {
            lines.push("250-AUTH PLAIN LOGIN");
        }
        lines.push("250 8BITMIME");
        self.say(&lines.join("\r\n")).await
    }

    async fn start_tls(&mut self) -> io::Result<()> {
        let options = &self.shared.options;
        if options.tls.is_none() || !options.offer_starttls || self.tls {
            return self.say("502 STARTTLS is not offered").await;
        }
        if !self.greeted {
            return self.say("503 EHLO first").await;
        }
        self.say("220 ready").await?;
        self.shared.event(SinkEvent::StartTls);
        self.upgrade().await
    }

    async fn authenticate(&mut self, words: Vec<&str>) -> io::Result<()> {
        let Some(expected) = locked(&self.shared.auth).clone().or_else(|| self.shared.options.auth.clone()) else {
            return self.say("502 AUTH is not offered").await;
        };
        if !self.greeted || self.auth.is_some() {
            return self.say("503 bad sequence").await;
        }
        if let Some(code) = self.shared.options.auth_reply {
            return self.say(&format!("{code} the auth reply")).await;
        }
        let mechanism = words.first().map_or_default(|word| word.to_ascii_uppercase());
        let initial = words.get(1).map(|word| (*word).to_owned());
        let given = match mechanism.as_str() {
            "PLAIN" => self.plain_credentials(initial).await?,
            "LOGIN" => self.login_credentials(initial).await?,
            _ => return self.say("504 unknown mechanism").await,
        };
        match given {
            Err(reply) => self.say(reply).await,
            Ok(given) if given == expected => {
                self.auth = Some(given);
                self.shared.event(SinkEvent::Auth);
                self.say("235 ok").await
            }
            Ok(_) => self.say("535 bad credentials").await,
        }
    }

    /// The user and password of `AUTH PLAIN`, or the reply that refuses them.
    async fn plain_credentials(&mut self, initial: Option<String>) -> io::Result<Result<(String, String), &'static str>> {
        let encoded = match initial {
            Some(text) => text,
            None => {
                self.say("334 ").await?;
                match self.next_line().await? {
                    Some(text) => text,
                    None => return Err(io::ErrorKind::UnexpectedEof.into()),
                }
            }
        };
        let Some(decoded) = decode_base64(&encoded) else {
            return Ok(Err("501 bad base64"));
        };
        // authorization id, user, password
        let parts: Vec<&[u8]> = decoded.split(|byte| *byte == 0).collect();
        let credentials = match parts.as_slice() {
            [_, user, password] => String::from_utf8(user.to_vec()).ok().zip(String::from_utf8(password.to_vec()).ok()),
            _ => None,
        };
        Ok(credentials.ok_or("501 bad credentials"))
    }

    /// The user and password of `AUTH LOGIN` (two steps), or the reply that refuses them.
    async fn login_credentials(&mut self, initial: Option<String>) -> io::Result<Result<(String, String), &'static str>> {
        let user = match initial {
            Some(text) => text,
            None => self.prompt("334 VXNlcm5hbWU6").await?,
        };
        let password = self.prompt("334 UGFzc3dvcmQ6").await?;
        Ok(decode_text(&user).zip(decode_text(&password)).ok_or("501 bad base64"))
    }

    async fn prompt(&mut self, text: &str) -> io::Result<String> {
        self.say(text).await?;
        self.next_line().await?.ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
    }

    async fn mail_from(&mut self, line: &str) -> io::Result<()> {
        if !self.greeted || self.from.is_some() {
            return self.say("503 bad sequence").await;
        }
        let Some(address) = path_after(line, "MAIL FROM:") else {
            return self.say("501 bad syntax").await;
        };
        self.shared.event(SinkEvent::MailFrom);
        if let Some(code) = self.shared.options.refuse_mail {
            return self.say(&format!("{code} refused")).await;
        }
        self.from = Some(address);
        self.say("250 ok").await
    }

    async fn rcpt_to(&mut self, line: &str) -> io::Result<()> {
        if self.from.is_none() {
            return self.say("503 bad sequence").await;
        }
        let Some(address) = path_after(line, "RCPT TO:") else {
            return self.say("501 bad syntax").await;
        };
        self.shared.event(SinkEvent::RcptTo);
        let options = &self.shared.options;
        let chosen = options.refuse_rcpt_to.iter().find(|refusal| refusal.address.eq_ignore_ascii_case(&address));
        let reply = match (chosen, options.refuse_rcpt) {
            (Some(refusal), _) => Some((refusal.code, format!("{} {}", refusal.code, refusal.text))),
            (None, Some(code)) => Some((code, format!("{code} refused"))),
            (None, None) => None,
        };
        let code = reply.as_ref().map_or(250, |(code, _)| *code);
        locked(&self.shared.rcpts).push((address.clone(), code));
        if let Some((_, text)) = reply {
            return self.say(&text).await;
        }
        self.to.push(address);
        self.say("250 ok").await
    }

    async fn data(&mut self) -> io::Result<()> {
        let Some(from) = self.from.clone().filter(|_| !self.to.is_empty()) else {
            return self.say("503 bad sequence").await;
        };
        self.shared.event(SinkEvent::Data);
        if let Some(code) = self.shared.options.data_reply {
            self.reset_transaction();
            return self.say(&format!("{code} the data reply")).await;
        }
        self.say("354 end with a dot").await?;
        let Some(data) = self.read_data().await? else {
            return Err(io::Error::other("message too long"));
        };
        if self.shared.options.close_after_dot {
            // The error ends the session, and the end of the session closes the socket: the client gets no reply.
            return Err(io::Error::other("closed after the dot"));
        }
        self.shared.pass_gate().await;
        if let Some(code) = self.shared.options.refuse_data {
            self.reset_transaction();
            return self.say(&format!("{code} refused")).await;
        }
        let message = SunkMessage { from, to: std::mem::take(&mut self.to), data, tls: self.tls, auth: self.auth.clone() };
        self.reset_transaction();
        self.shared.take(message);
        self.say("250 ok").await
    }

    /// The data up to the line `.`, with the dot-stuffing removed; `None` (after a `500`) when it is over the limit.
    async fn read_data(&mut self) -> io::Result<Option<String>> {
        let mut data = String::new();
        loop {
            let Some(line) = self.next_line().await? else {
                return Err(io::ErrorKind::UnexpectedEof.into());
            };
            if line == "." {
                return Ok(Some(data));
            }
            data.push_str(line.strip_prefix('.').unwrap_or(&line));
            data.push_str("\r\n");
            if data.len() > MAX_MESSAGE {
                self.say("500 message too long").await?;
                return Ok(None);
            }
        }
    }
}
