//! A save server that owns the database file, and the client that runs SQL through it.

use std::{
    hash::BuildHasher,
    io::{BufReader, BufWriter, Read, Write},
    net::{TcpListener, TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::Context;

use super::{
    exec::{Rows, SqlExec, Stmt, Value},
    local::LocalExec,
};

/// Sent first on every connection, so that a stray client or server fails fast.
const MAGIC: &[u8; 8] = b"SSEQSAVE";
/// Bumped whenever the framing below changes.
const PROTOCOL: u32 = 1;
/// How long a client waits to reach a server named by an address file before deciding it is gone.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a client keeps retrying a request across a lost connection, which covers a server
/// restart. Past it the request fails and so does the write queue.
const RETRY_FOR: Duration = Duration::from_secs(600);

/// The file announcing a running server for `db`: its address, then its token.
pub fn addr_path(db: &Path) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(".addr");
    PathBuf::from(name)
}

/// Append `x` as a little-endian `u32`, failing if it does not fit.
fn put_u32(out: &mut Vec<u8>, x: usize) -> std::io::Result<()> {
    let x = u32::try_from(x).map_err(|_| std::io::Error::other("length exceeds u32"))?;
    out.extend_from_slice(&x.to_le_bytes());
    Ok(())
}

/// Append `v` as a tag byte followed by its payload.
fn put_value(out: &mut Vec<u8>, v: &Value) -> std::io::Result<()> {
    match v {
        Value::Null => out.push(0),
        Value::Int(x) => {
            out.push(1);
            out.extend_from_slice(&x.to_le_bytes());
        }
        Value::Text(x) => {
            out.push(2);
            out.extend_from_slice(&(x.len() as u64).to_le_bytes());
            out.extend_from_slice(x.as_bytes());
        }
        Value::Blob(x) => {
            out.push(3);
            out.extend_from_slice(&(x.len() as u64).to_le_bytes());
            out.extend_from_slice(x);
        }
    }
    Ok(())
}

/// A cursor over one received frame.
struct Frame<'a>(&'a [u8]);

impl Frame<'_> {
    /// Split `n` bytes off the front.
    fn take(&mut self, n: usize) -> std::io::Result<&[u8]> {
        if self.0.len() < n {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "truncated frame",
            ));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    /// Read one byte.
    fn u8(&mut self) -> std::io::Result<u8> {
        Ok(self.take(1)?[0])
    }

    /// Read a little-endian `u32`.
    fn u32(&mut self) -> std::io::Result<usize> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()) as usize)
    }

    /// Read a little-endian `u64`.
    fn u64(&mut self) -> std::io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    /// Read `len` bytes of UTF-8.
    fn string(&mut self, len: usize) -> std::io::Result<String> {
        String::from_utf8(self.take(len)?.to_vec())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Read a value written by [`put_value`].
    fn value(&mut self) -> std::io::Result<Value> {
        Ok(match self.u8()? {
            0 => Value::Null,
            1 => Value::Int(self.u64()? as i64),
            2 => {
                let len = self.u64()? as usize;
                Value::Text(self.string(len)?.into())
            }
            3 => {
                let len = self.u64()? as usize;
                Value::Blob(self.take(len)?.into())
            }
            t => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("unknown value tag {t}"),
                ));
            }
        })
    }
}

/// Send `payload` behind its `u64` length.
fn write_frame(w: &mut impl Write, payload: &[u8]) -> std::io::Result<()> {
    w.write_all(&(payload.len() as u64).to_le_bytes())?;
    w.write_all(payload)?;
    w.flush()
}

/// Receive one frame written by [`write_frame`].
fn read_frame(r: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut len = [0; 8];
    r.read_exact(&mut len)?;
    let mut buf = vec![0; u64::from_le_bytes(len) as usize];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

/// Encode a batch of statements as a request payload.
fn encode_request(stmts: &[Stmt]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(stmts.iter().map(|s| s.size() + s.sql.len() + 16).sum());
    put_u32(&mut out, stmts.len())?;
    for stmt in stmts {
        put_u32(&mut out, stmt.sql.len())?;
        out.extend_from_slice(stmt.sql.as_bytes());
        put_u32(&mut out, stmt.params.len())?;
        for v in &stmt.params {
            put_value(&mut out, v)?;
        }
    }
    Ok(out)
}

/// Decode a payload written by [`encode_request`].
fn decode_request(buf: &[u8]) -> std::io::Result<Vec<Stmt>> {
    let mut f = Frame(buf);
    (0..f.u32()?)
        .map(|_| {
            let len = f.u32()?;
            let sql = f.string(len)?;
            let params = (0..f.u32()?)
                .map(|_| f.value())
                .collect::<std::io::Result<_>>()?;
            Ok(Stmt::new(sql, params))
        })
        .collect()
}

/// Encode the rows of each statement, or the error that rolled the batch back.
fn encode_response(result: &anyhow::Result<Vec<Rows>>) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    match result {
        Ok(results) => {
            out.push(0);
            put_u32(&mut out, results.len())?;
            for rows in results {
                put_u32(&mut out, rows.len())?;
                for row in rows {
                    put_u32(&mut out, row.len())?;
                    for v in row {
                        put_value(&mut out, v)?;
                    }
                }
            }
        }
        Err(e) => {
            out.push(1);
            out.extend_from_slice(format!("{e:#}").as_bytes());
        }
    }
    Ok(out)
}

/// The rows of a response, or the server's error message as `Ok(Err(..))`, which a retry cannot
/// fix.
fn decode_response(buf: &[u8]) -> std::io::Result<Result<Vec<Rows>, String>> {
    let mut f = Frame(buf);
    if f.u8()? == 1 {
        return Ok(Err(String::from_utf8_lossy(f.0).into_owned()));
    }
    let results = (0..f.u32()?)
        .map(|_| {
            (0..f.u32()?)
                .map(|_| (0..f.u32()?).map(|_| f.value()).collect())
                .collect()
        })
        .collect::<std::io::Result<_>>()?;
    Ok(Ok(results))
}

/// One authenticated connection to a server.
struct Conn {
    r: BufReader<TcpStream>,
    w: BufWriter<TcpStream>,
}

impl Conn {
    /// Connect to the server at `addr` and authenticate with `token`.
    fn connect(addr: &str, token: &str) -> anyhow::Result<Self> {
        let sock = addr
            .to_socket_addrs()?
            .next()
            .with_context(|| format!("{addr} resolves to no address"))?;
        let stream = TcpStream::connect_timeout(&sock, CONNECT_TIMEOUT)?;
        stream.set_nodelay(true)?;
        let mut conn = Self {
            r: BufReader::new(stream.try_clone()?),
            w: BufWriter::new(stream),
        };
        let mut hello = MAGIC.to_vec();
        hello.extend_from_slice(&PROTOCOL.to_le_bytes());
        hello.extend_from_slice(token.as_bytes());
        write_frame(&mut conn.w, &hello)?;
        let reply = read_frame(&mut conn.r)?;
        anyhow::ensure!(
            reply == b"ok",
            "save server at {addr} refused us: {}",
            String::from_utf8_lossy(&reply)
        );
        Ok(conn)
    }

    /// Send one request and wait for its response.
    fn call(&mut self, request: &[u8]) -> std::io::Result<Result<Vec<Rows>, String>> {
        write_frame(&mut self.w, request)?;
        decode_response(&read_frame(&mut self.r)?)
    }
}

/// Runs SQL on a save server.
///
/// Every request is a whole transaction on the server, so resending one after a lost connection
/// is safe as long as it is idempotent; the save's writes are upserts, and the inserts of
/// [`SaveStore`](super::SaveStore) that are not re-read their row when the insert finds it taken.
pub struct RemoteExec {
    addr: String,
    token: String,
    /// Idle connections. Each request takes one, so the commit thread and readers do not wait on
    /// each other's round trips.
    idle: Mutex<Vec<Conn>>,
}

impl std::fmt::Debug for RemoteExec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteExec")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl RemoteExec {
    /// Connect to the server announced next to `db`, if there is an announcement and the server
    /// behind it answers. An announcement nobody answers is left by a server that died; the caller
    /// then opens the file itself.
    pub fn discover(db: &Path) -> anyhow::Result<Option<Self>> {
        let addr_file = addr_path(db);
        let Ok(text) = std::fs::read_to_string(&addr_file) else {
            return Ok(None);
        };
        let mut lines = text.lines();
        let (Some(addr), Some(token)) = (lines.next(), lines.next()) else {
            tracing::warn!("ignoring malformed save server announcement {addr_file:?}");
            return Ok(None);
        };
        match Conn::connect(addr, token) {
            Ok(conn) => {
                tracing::info!("saving through the save server at {addr}");
                Ok(Some(Self {
                    addr: addr.to_owned(),
                    token: token.to_owned(),
                    idle: Mutex::new(vec![conn]),
                }))
            }
            Err(e) => {
                tracing::warn!(
                    "{addr_file:?} names a save server at {addr} that does not answer ({e:#}); \
                     opening the file directly"
                );
                Ok(None)
            }
        }
    }
}

impl SqlExec for RemoteExec {
    fn batch(&self, stmts: &[Stmt]) -> anyhow::Result<Vec<Rows>> {
        let request = encode_request(stmts)?;
        let start = Instant::now();
        let mut delay = Duration::from_millis(100);
        loop {
            let conn = self.idle.lock().unwrap().pop();
            let attempt = conn
                .map_or_else(|| Conn::connect(&self.addr, &self.token), Ok)
                .and_then(|mut conn| Ok((conn.call(&request)?, conn)));
            match attempt {
                Ok((result, conn)) => {
                    self.idle.lock().unwrap().push(conn);
                    return result.map_err(|e| anyhow::anyhow!("save server: {e}"));
                }
                Err(e) if start.elapsed() < RETRY_FOR => {
                    tracing::warn!(
                        "lost the save server at {} ({e:#}); retrying in {delay:?}",
                        self.addr
                    );
                    std::thread::sleep(delay);
                    delay = (delay * 2).min(Duration::from_secs(10));
                }
                Err(e) => {
                    return Err(e.context(format!(
                        "save server at {} unreachable for {RETRY_FOR:?}",
                        self.addr
                    )));
                }
            }
        }
    }
}

/// A token no one without read access to the announcement can guess.
fn new_token() -> String {
    let state = std::collections::hash_map::RandomState::new();
    let parts: Vec<u64> = (0..2u64)
        .map(|i| state.hash_one((i, std::process::id(), Instant::now())))
        .collect();
    format!("{:016x}{:016x}", parts[0], parts[1])
}

/// Write the announcement so that only the owner can read the token.
fn announce(db: &Path, addr: &str, token: &str) -> anyhow::Result<()> {
    let file = addr_path(db);
    let tmp = file.with_extension("addr.tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.open(&tmp)?;
    writeln!(f, "{addr}\n{token}")?;
    f.sync_all()?;
    std::fs::rename(&tmp, &file)?;
    Ok(())
}

/// The database a server holds, emptied when the server stops so that the file is released even
/// while clients stay connected.
type Shared = Arc<RwLock<Option<LocalExec>>>;

/// A running save server: it holds the database file and answers clients until dropped.
pub struct Server {
    db: PathBuf,
    /// The address clients connect to, as announced.
    pub addr: String,
    exec: Shared,
    stop: Arc<AtomicBool>,
    local: std::net::SocketAddr,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(addr_path(&self.db));
        self.stop.store(true, Ordering::Release);
        // Waits for the batch in flight, then closes the file.
        *self.exec.write().unwrap() = None;
        // Wake the accept loop so that it sees `stop`.
        let _ = TcpStream::connect_timeout(&self.local, CONNECT_TIMEOUT);
    }
}

/// The host name clients on other machines reach this one by.
fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|h| h.trim().to_owned())
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "localhost".to_owned())
}

/// Open the save at `path` (a save directory or `.db` file) and serve it on `bind`, announcing
/// `host` (default: this machine's name) and the bound port to clients.
///
/// Returns once the server is listening; connections are handled on background threads.
pub fn serve(path: &Path, bind: &str, host: Option<&str>) -> anyhow::Result<Server> {
    let db = super::db_path(path)?;
    let exec: Shared = Arc::new(RwLock::new(Some(LocalExec::open(&db)?)));
    let listener = TcpListener::bind(bind).with_context(|| format!("binding {bind}"))?;
    let port = listener.local_addr()?.port();
    let local = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let stop = Arc::new(AtomicBool::new(false));
    let addr = format!("{}:{port}", host.map_or_else(hostname, str::to_owned));
    let token = new_token();
    announce(&db, &addr, &token)?;
    tracing::info!("serving {db:?} at {addr}");

    let (accept_exec, accept_stop) = (Arc::clone(&exec), Arc::clone(&stop));
    std::thread::Builder::new()
        .name("save-accept".into())
        .spawn(move || {
            for stream in listener.incoming() {
                if accept_stop.load(Ordering::Acquire) {
                    return;
                }
                let Ok(stream) = stream else { continue };
                let exec = Arc::clone(&accept_exec);
                let token = token.clone();
                let _ = std::thread::Builder::new()
                    .name("save-client".into())
                    .spawn(move || {
                        let peer = stream.peer_addr().ok();
                        if let Err(e) = handle(stream, &exec, &token) {
                            tracing::info!("client {peer:?} left: {e:#}");
                        }
                    });
            }
        })?;
    Ok(Server {
        db,
        addr,
        exec,
        stop,
        local,
    })
}

/// Serve one client until it disconnects.
fn handle(stream: TcpStream, exec: &RwLock<Option<LocalExec>>, token: &str) -> anyhow::Result<()> {
    stream.set_nodelay(true)?;
    let mut r = BufReader::new(stream.try_clone()?);
    let mut w = BufWriter::new(stream);
    let hello = read_frame(&mut r)?;
    let mut expected = MAGIC.to_vec();
    expected.extend_from_slice(&PROTOCOL.to_le_bytes());
    expected.extend_from_slice(token.as_bytes());
    if hello != expected {
        let why = if hello.starts_with(MAGIC) {
            "wrong token or protocol version"
        } else {
            "not a save client"
        };
        write_frame(&mut w, why.as_bytes())?;
        anyhow::bail!("{why}");
    }
    write_frame(&mut w, b"ok")?;
    loop {
        let request = match read_frame(&mut r) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let stmts = decode_request(&request)?;
        let exec = exec.read().unwrap();
        // Hanging up makes the client retry, and find the next server.
        let exec = exec.as_ref().context("the server is stopping")?;
        let result = exec.batch(&stmts);
        write_frame(&mut w, &encode_response(&result)?)?;
    }
}
