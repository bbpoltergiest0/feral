//! Authenticated, point-to-point transport for Feral’s feed.
//!
//! Both endpoints pin the other device's complete X25519 public key out of band.
//! Noise IK authenticates the responder key and proves possession of the
//! initiator key. We verify the initiator's pin before sending the handshake
//! response. No application data is accepted in either handshake message.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use curve25519_dalek::montgomery::MontgomeryPoint;
use rustix::fs::{Mode, OFlags};
use snow::{Builder, HandshakeState, TransportState};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    fmt, fs,
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream},
    os::unix::fs::MetadataExt,
    path::Path,
    str::FromStr,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub const PORT: u16 = 43157;
const NOISE_PROTOCOL: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
const PROLOGUE: &[u8] = b"gupip feed sync v1";
const PAIRING_PREFIX: &str = "gupip1:";
const KEY_LEN: usize = 32;
const KEY_FILE_LEN: usize = 2 * KEY_LEN;
const PUBLIC_KEY_CHARS: usize = 43;
const MAX_RECORD_DATA: usize = 60 * 1024;
const NOISE_TAG_LEN: usize = 16;
const MAX_RECORD: usize = MAX_RECORD_DATA + NOISE_TAG_LEN;
const MAX_HANDSHAKE: usize = 128;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const RECORD_TIMEOUT: Duration = Duration::from_secs(8);
const SESSION_TIMEOUT: Duration = Duration::from_secs(120);

/// A device's public identity. Transfer this code to trusted peers.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct PublicKey([u8; KEY_LEN]);

impl fmt::Display for PublicKey {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{PAIRING_PREFIX}{}", URL_SAFE_NO_PAD.encode(self.0))
    }
}

impl FromStr for PublicKey {
    type Err = io::Error;

    fn from_str(code: &str) -> io::Result<Self> {
        let encoded = code
            .trim()
            .strip_prefix(PAIRING_PREFIX)
            .ok_or_else(invalid_code)?;
        Self::decode(encoded)
    }
}

impl PublicKey {
    fn decode(encoded: &str) -> io::Result<Self> {
        if encoded.len() != PUBLIC_KEY_CHARS {
            return Err(invalid_code());
        }
        let public_key = URL_SAFE_NO_PAD
            .decode(encoded)
            .ok()
            .and_then(|decoded| decoded.try_into().ok())
            .ok_or_else(invalid_code)?;
        if !valid_point(public_key) {
            return Err(invalid_code());
        }
        Ok(Self(public_key))
    }
}

/// A paired peer's address and public identity.
#[derive(Clone, Eq, PartialEq)]
pub struct Pairing {
    pub address: Ipv4Addr,
    pub public_key: PublicKey,
}

impl fmt::Display for Pairing {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "{PAIRING_PREFIX}{}:{}",
            self.address,
            URL_SAFE_NO_PAD.encode(self.public_key.0)
        )
    }
}

impl FromStr for Pairing {
    type Err = io::Error;

    fn from_str(code: &str) -> io::Result<Self> {
        let (address, encoded) = code
            .trim()
            .strip_prefix(PAIRING_PREFIX)
            .and_then(|code| code.split_once(':'))
            .ok_or_else(invalid_code)?;
        let address: Ipv4Addr = address.parse().map_err(|_| invalid_code())?;
        check_address(address)?;
        Ok(Self {
            address,
            public_key: PublicKey::decode(encoded)?,
        })
    }
}

/// The private identity file belongs under the device's local application data.
pub struct Identity {
    private: Zeroizing<[u8; KEY_LEN]>,
    public: PublicKey,
}

impl Identity {
    pub fn load_or_create(path: &Path) -> io::Result<Self> {
        match Self::load(path) {
            Ok(identity) => return Ok(identity),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let identity = Self::generate()?;
        let dir = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut stage = tempfile::NamedTempFile::new_in(dir)?;
        stage.write_all(&identity.private[..])?;
        stage.write_all(&identity.public.0)?;
        stage.as_file().sync_all()?;
        match stage.persist_noclobber(path) {
            Ok(_) => {
                let _ = fsync_dir(dir);
                Ok(identity)
            }
            // A simultaneous launch may have created its own identity.
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Self::load(path),
            Err(error) => Err(error.error),
        }
    }

    pub fn pairing(&self, address: Ipv4Addr) -> io::Result<Pairing> {
        check_address(address)?;
        Ok(Pairing {
            address,
            public_key: self.public,
        })
    }

    pub fn public_key(&self) -> PublicKey {
        self.public
    }

    fn generate() -> io::Result<Self> {
        let key = builder()?.generate_keypair().map_err(noise_setup_error)?;
        let private = Zeroizing::new(key.private);
        Ok(Self {
            private: Zeroizing::new(
                private[..]
                    .try_into()
                    .map_err(|_| io::Error::other("Noise generated an invalid private key."))?,
            ),
            public: PublicKey(
                key.public
                    .try_into()
                    .map_err(|_| io::Error::other("Noise generated an invalid public key."))?,
            ),
        })
    }

    fn load(path: &Path) -> io::Result<Self> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let mut file = fs::File::from(rustix::fs::open(path, flags, Mode::empty())?);
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.mode() & 0o077 != 0 || metadata.nlink() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The Feral identity must be a private regular file.",
            ));
        }
        if metadata.len() != KEY_FILE_LEN as u64 {
            return Err(invalid_data("The Feral identity file is malformed."));
        }
        let mut private = Zeroizing::new([0; KEY_LEN]);
        let mut public = [0; KEY_LEN];
        file.read_exact(&mut private[..])?;
        file.read_exact(&mut public)?;
        if *private == [0; KEY_LEN]
            || MontgomeryPoint::mul_base_clamped(*private).to_bytes() != public
        {
            return Err(invalid_data("The Feral identity file is malformed."));
        }
        Ok(Self {
            private,
            public: PublicKey(public),
        })
    }
}

pub fn is_private_ipv4(address: Ipv4Addr) -> bool {
    let [a, b, _, _] = address.octets();
    address.is_private()
        || (a == 100 && (64..128).contains(&b) && address != Ipv4Addr::new(100, 100, 100, 100))
}

fn check_address(address: Ipv4Addr) -> io::Result<()> {
    if is_private_ipv4(address) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Use a private or Tailscale IPv4 address.",
        ))
    }
}

/// An accepted, unauthenticated TCP connection ready for Noise IK authentication
/// on a worker thread so stalled handshakes never block the accept loop.
pub struct Incoming {
    socket: TcpStream,
}

impl Incoming {
    /// Completes the Noise IK responder handshake with a bounded deadline.
    pub fn authenticate(self, identity: &Identity, allowed: &[PublicKey]) -> io::Result<Stream> {
        if allowed.is_empty() {
            return Err(untrusted_peer());
        }
        authenticate(self.socket, identity, Handshake::Responder(allowed))
    }
}

/// Listens strictly on the requested private address.
pub struct Listener(TcpListener);

impl Listener {
    pub fn bind(local: Ipv4Addr) -> io::Result<Self> {
        check_address(local)?;
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        socket.set_reuse_address(true)?;
        socket.bind(&SocketAddr::V4(SocketAddrV4::new(local, PORT)).into())?;
        socket.listen(16)?;
        Ok(Self(socket.into()))
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.0.set_nonblocking(nonblocking)
    }

    /// Accepts a raw TCP connection without performing the Noise handshake.
    /// Call [`Incoming::authenticate`] on a worker thread to avoid head-of-line blocking.
    pub fn accept_raw(&self) -> io::Result<Incoming> {
        let (socket, _) = self.0.accept()?;
        Ok(Incoming { socket })
    }

    /// Blocks for an incoming connection by default. Each handshake has a deadline.
    pub fn accept(&self, identity: &Identity, allowed: &[PublicKey]) -> io::Result<Stream> {
        self.accept_raw()?.authenticate(identity, allowed)
    }
}

pub fn dial(identity: &Identity, peer: &Pairing) -> io::Result<Stream> {
    check_address(peer.address)?;
    if identity.public == peer.public_key {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose another paired device.",
        ));
    }
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    socket.connect_timeout(
        &SocketAddr::V4(SocketAddrV4::new(peer.address, PORT)).into(),
        CONNECT_TIMEOUT,
    )?;
    authenticate(
        socket.into(),
        identity,
        Handshake::Initiator(peer.public_key),
    )
}

fn builder() -> io::Result<Builder<'static>> {
    let params = NOISE_PROTOCOL.parse().map_err(noise_setup_error)?;
    Builder::new(params)
        .prologue(PROLOGUE)
        .map_err(noise_setup_error)
}

enum Handshake<'a> {
    Initiator(PublicKey),
    Responder(&'a [PublicKey]),
}

fn authenticate(
    mut socket: TcpStream,
    identity: &Identity,
    handshake: Handshake<'_>,
) -> io::Result<Stream> {
    let SocketAddr::V4(peer) = socket.peer_addr()? else {
        return Err(untrusted_peer());
    };
    socket.set_nonblocking(false)?;
    socket.set_nodelay(true)?;
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let mut timeouts = SocketTimeouts::default();
    let ready = builder()?
        .local_private_key(&identity.private[..])
        .map_err(noise_setup_error)?;
    let mut frame = [0; MAX_HANDSHAKE + 2];
    let (state, peer_key) = match handshake {
        Handshake::Initiator(pin) => {
            let mut state = ready
                .remote_public_key(&pin.0)
                .and_then(Builder::build_initiator)
                .map_err(noise_setup_error)?;
            send_handshake(&mut socket, &mut state, &mut frame, deadline, &mut timeouts)?;
            receive_handshake(&mut socket, &mut state, &mut frame, deadline, &mut timeouts)?;
            (state, pin)
        }
        Handshake::Responder(allowed) => {
            let mut state = ready.build_responder().map_err(noise_setup_error)?;
            receive_handshake(&mut socket, &mut state, &mut frame, deadline, &mut timeouts)?;
            let key = state
                .get_remote_static()
                .and_then(|key| key.try_into().ok())
                .map(PublicKey)
                .ok_or_else(untrusted_peer)?;
            if identity.public == key || !allowed.contains(&key) {
                return Err(untrusted_peer());
            }
            send_handshake(&mut socket, &mut state, &mut frame, deadline, &mut timeouts)?;
            (state, key)
        }
    };
    Ok(Stream {
        socket,
        peer: *peer.ip(),
        peer_key,
        state: state.into_transport_mode().map_err(noise_setup_error)?,
        frame: vec![0; MAX_RECORD + 2],
        plain: Zeroizing::new(vec![0; MAX_RECORD_DATA]),
        unread: 0..0,
        deadline: Instant::now() + SESSION_TIMEOUT,
        timeouts,
        failed: false,
    })
}

fn send_handshake(
    socket: &mut TcpStream,
    state: &mut HandshakeState,
    frame: &mut [u8],
    deadline: Instant,
    timeouts: &mut SocketTimeouts,
) -> io::Result<()> {
    let n = state
        .write_message(&[], &mut frame[2..])
        .map_err(noise_setup_error)?;
    send_frame(socket, frame, n, deadline, timeouts)
}

fn receive_handshake(
    socket: &mut TcpStream,
    state: &mut HandshakeState,
    frame: &mut [u8],
    deadline: Instant,
    timeouts: &mut SocketTimeouts,
) -> io::Result<()> {
    let size =
        receive_frame(socket, &mut frame[2..], deadline, timeouts)?.ok_or_else(untrusted_peer)?;
    // Both IK handshake messages start with a 32-byte ephemeral public key.
    // Snow's default X25519 resolver does not reject all-zero DH results.
    let remote_ephemeral = frame[2..2 + size]
        .get(..KEY_LEN)
        .and_then(|bytes| bytes.try_into().ok());
    if !remote_ephemeral.is_some_and(valid_point) {
        return Err(untrusted_peer());
    }
    let n = state
        .read_message(&frame[2..2 + size], &mut [])
        .map_err(|_| untrusted_peer())?;
    if n != 0 {
        return Err(invalid_data("Unexpected data in the pairing handshake."));
    }
    Ok(())
}

/// An authenticated, encrypted byte stream. One connection serves one feed exchange.
pub struct Stream {
    socket: TcpStream,
    peer: Ipv4Addr,
    peer_key: PublicKey,
    state: TransportState,
    frame: Vec<u8>,
    plain: Zeroizing<Vec<u8>>,
    unread: std::ops::Range<usize>,
    deadline: Instant,
    timeouts: SocketTimeouts,
    failed: bool,
}

impl Stream {
    pub fn peer(&self) -> Ipv4Addr {
        self.peer
    }

    pub fn peer_key(&self) -> PublicKey {
        self.peer_key
    }

    fn record_deadline(&self) -> Instant {
        self.deadline.min(Instant::now() + RECORD_TIMEOUT)
    }

    fn fail_on_error<T>(&mut self, result: io::Result<T>) -> io::Result<T> {
        if result.is_err() {
            self.failed = true;
            let _ = self.socket.shutdown(Shutdown::Both);
        }
        result
    }

    fn receive(&mut self, deadline: Instant) -> io::Result<usize> {
        let Some(n) = receive_frame(
            &mut self.socket,
            &mut self.frame[2..],
            deadline,
            &mut self.timeouts,
        )?
        else {
            return Ok(0);
        };
        if n <= NOISE_TAG_LEN {
            return Err(invalid_data("Invalid encrypted record length."));
        }
        self.state
            .read_message(&self.frame[2..2 + n], &mut self.plain[..])
            .map_err(|_| invalid_data("Invalid encrypted record."))
    }
}

impl Read for Stream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.failed {
            return Err(closed());
        }
        if self.unread.is_empty() {
            let result = self.receive(self.record_deadline());
            self.unread = 0..self.fail_on_error(result)?;
        }
        let n = out.len().min(self.unread.len());
        let end = self.unread.start + n;
        out[..n].copy_from_slice(&self.plain[self.unread.start..end]);
        self.unread.start = end;
        Ok(n)
    }
}

impl Write for Stream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        if self.failed {
            return Err(closed());
        }
        let n = data.len().min(MAX_RECORD_DATA);
        let deadline = self.record_deadline();
        let result = self
            .state
            .write_message(&data[..n], &mut self.frame[2..])
            .map_err(|_| invalid_data("Could not encrypt record."))
            .and_then(|len| {
                send_frame(
                    &mut self.socket,
                    &mut self.frame,
                    len,
                    deadline,
                    &mut self.timeouts,
                )
            });
        self.fail_on_error(result)?;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.failed { Err(closed()) } else { Ok(()) }
    }
}

const TIMEOUT_SLOP: Duration = Duration::from_millis(250);

#[derive(Default)]
struct SocketTimeouts {
    read: Option<Duration>,
    write: Option<Duration>,
}

impl SocketTimeouts {
    fn should_update(applied: Option<Duration>, left: Duration) -> bool {
        match applied {
            None => true,
            Some(prev) => {
                left > prev + TIMEOUT_SLOP
                    || prev.saturating_sub(left) >= TIMEOUT_SLOP
                    || left.saturating_mul(2) < prev
            }
        }
    }

    fn ensure_read(&mut self, socket: &TcpStream, deadline: Instant) -> io::Result<()> {
        let left = remaining(deadline)?;
        if Self::should_update(self.read, left) {
            socket.set_read_timeout(Some(left))?;
            self.read = Some(left);
        }
        Ok(())
    }

    fn ensure_write(&mut self, socket: &TcpStream, deadline: Instant) -> io::Result<()> {
        let left = remaining(deadline)?;
        if Self::should_update(self.write, left) {
            socket.set_write_timeout(Some(left))?;
            self.write = Some(left);
        }
        Ok(())
    }
}

fn send_frame(
    socket: &mut TcpStream,
    frame: &mut [u8],
    len: usize,
    deadline: Instant,
    timeouts: &mut SocketTimeouts,
) -> io::Result<()> {
    let header = u16::try_from(len)
        .map_err(|_| invalid_data("Record is too large."))?
        .to_be_bytes();
    frame[..2].copy_from_slice(&header);
    let mut rest = &frame[..2 + len];
    while !rest.is_empty() {
        timeouts.ensure_write(socket, deadline)?;
        match socket.write(rest) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => rest = &rest[n..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(io_timeout(error)),
        }
    }
    Ok(())
}

fn receive_frame(
    socket: &mut TcpStream,
    frame: &mut [u8],
    deadline: Instant,
    timeouts: &mut SocketTimeouts,
) -> io::Result<Option<usize>> {
    let mut header = [0; 2];
    match receive_bytes(socket, &mut header, deadline, timeouts)? {
        0 => return Ok(None),
        2 => {}
        _ => return Err(io::ErrorKind::UnexpectedEof.into()),
    }
    let len = u16::from_be_bytes(header) as usize;
    if len == 0 || len > frame.len() {
        return Err(invalid_data("Invalid record length."));
    }
    if receive_bytes(socket, &mut frame[..len], deadline, timeouts)? != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(len))
}

fn receive_bytes(
    socket: &mut TcpStream,
    out: &mut [u8],
    deadline: Instant,
    timeouts: &mut SocketTimeouts,
) -> io::Result<usize> {
    let mut consumed = 0;
    while consumed < out.len() {
        timeouts.ensure_read(socket, deadline)?;
        match socket.read(&mut out[consumed..]) {
            Ok(0) => break,
            Ok(n) => consumed += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(io_timeout(error)),
        }
    }
    Ok(consumed)
}

fn fsync_dir(dir: &Path) -> io::Result<()> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let fd = rustix::fs::open(dir, flags, Mode::empty())?;
    match rustix::fs::fsync(&fd) {
        Ok(()) => Ok(()),
        Err(err)
            if err == rustix::io::Errno::INVAL
                || err == rustix::io::Errno::OPNOTSUPP
                || err == rustix::io::Errno::NOTSUP
                || err == rustix::io::Errno::ROFS =>
        {
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or_else(timed_out)
}

fn io_timeout(error: io::Error) -> io::Error {
    match error.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => timed_out(),
        _ => error,
    }
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "The connection timed out.")
}

fn noise_setup_error(_: snow::Error) -> io::Error {
    io::Error::other("Could not set up the Noise connection.")
}

fn untrusted_peer() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "The peer could not be authenticated.",
    )
}

fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn invalid_code() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "Invalid Feral pairing code.")
}

fn valid_point(bytes: [u8; KEY_LEN]) -> bool {
    // An X25519 multiplication with a fixed, non-secret scalar detects low-order inputs.
    MontgomeryPoint(bytes).mul_clamped([42; KEY_LEN]).to_bytes() != [0; KEY_LEN]
}

fn closed() -> io::Error {
    io::Error::new(
        io::ErrorKind::BrokenPipe,
        "The encrypted connection is closed.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, thread};

    fn loopback() -> TcpListener {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()
    }

    #[test]
    fn private_endpoints_and_public_codes() {
        let identity = Identity::generate().unwrap();
        let key = identity.public_key();
        assert!(key.to_string().parse::<PublicKey>().unwrap() == key);
        for address in ["10.0.0.1", "172.16.0.1", "192.168.10.1", "100.64.22.9"] {
            let pair = identity.pairing(address.parse().unwrap()).unwrap();
            assert!(pair.to_string().parse::<Pairing>().unwrap() == pair);
        }
        for address in [
            "0.0.0.0",
            "127.0.0.1",
            "172.32.0.1",
            "8.8.8.8",
            "100.100.100.100",
        ] {
            let ip = address.parse().unwrap();
            assert!(Listener::bind(ip).is_err());
            assert!(identity.pairing(ip).is_err());
            assert!(
                format!("{PAIRING_PREFIX}{ip}:{}", URL_SAFE_NO_PAD.encode(key.0))
                    .parse::<Pairing>()
                    .is_err()
            );
        }
        assert!(!valid_point([0; KEY_LEN]));
        let mut low_order = [0; KEY_LEN];
        low_order[0] = 1;
        assert!(
            format!("{PAIRING_PREFIX}{}", URL_SAFE_NO_PAD.encode(low_order))
                .parse::<PublicKey>()
                .is_err()
        );
    }

    #[test]
    fn identity_round_trips_and_rejects_modified_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity");
        let original = Identity::load_or_create(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert!(Identity::load_or_create(&path).unwrap().public == original.public);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Identity::load_or_create(&path).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let wrong = Identity::generate().unwrap();
        fs::File::options()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&wrong.public.0)
            .unwrap();
        assert!(Identity::load_or_create(&path).is_err());
    }

    #[test]
    fn peer_allowlist_and_duplex_records() {
        let listener = loopback();
        let addr = listener.local_addr().unwrap();
        let host = Identity::generate().unwrap();
        let host_key = host.public;
        let sender = Identity::generate().unwrap();
        let sender_key = sender.public;
        let other_key = Identity::generate().unwrap().public;
        let response = thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            let mut session = authenticate(
                socket,
                &host,
                Handshake::Responder(&[other_key, sender_key]),
            )
            .unwrap();
            assert!(session.peer_key() == sender_key && session.peer() == Ipv4Addr::LOCALHOST);
            let mut bytes = vec![0; MAX_RECORD_DATA * 2 + 5];
            session.read_exact(&mut bytes).unwrap();
            assert!(bytes.iter().all(|&b| b == 0x2a));
            session.write_all(b"response").unwrap();
        });
        let socket = TcpStream::connect(addr).unwrap();
        let mut session = authenticate(socket, &sender, Handshake::Initiator(host_key)).unwrap();
        assert!(session.peer_key() == host_key);
        session
            .write_all(&vec![0x2a; MAX_RECORD_DATA * 2 + 5])
            .unwrap();
        session.flush().unwrap();
        let mut reply = Vec::new();
        session.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, b"response");
        response.join().unwrap();
    }

    #[test]
    fn incorrect_pins_are_rejected_on_both_sides() {
        for bad_responder in [false, true] {
            let listener = loopback();
            let addr = listener.local_addr().unwrap();
            let host = Identity::generate().unwrap();
            let sender = Identity::generate().unwrap();
            let other = Identity::generate().unwrap().public;
            let host_pin = if bad_responder { other } else { host.public };
            let sender_pin = if bad_responder { sender.public } else { other };
            let attempt = thread::spawn(move || {
                let (socket, _) = listener.accept().unwrap();
                authenticate(socket, &host, Handshake::Responder(&[sender_pin]))
                    .err()
                    .map(|error| error.kind())
            });
            let socket = TcpStream::connect(addr).unwrap();
            assert!(authenticate(socket, &sender, Handshake::Initiator(host_pin)).is_err());
            assert_eq!(
                attempt.join().unwrap(),
                Some(io::ErrorKind::PermissionDenied)
            );
        }
    }

    #[test]
    fn rejects_oversized_record_and_bounds_stalled_read() {
        let listener = loopback();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        client.write_all(&u16::MAX.to_be_bytes()).unwrap();
        let mut timeouts = SocketTimeouts::default();
        let error = receive_frame(
            &mut server,
            &mut [0; 128],
            Instant::now() + Duration::from_secs(1),
            &mut timeouts,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);

        client.write_all(&[0]).unwrap();
        let error = receive_frame(
            &mut server,
            &mut [0; 128],
            Instant::now() + Duration::from_millis(55),
            &mut timeouts,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn socket_timeouts_skip_redundant_updates_but_track_shifts_and_stalls() {
        let eight = Duration::from_secs(8);
        let five = Duration::from_secs(5);
        assert!(SocketTimeouts::should_update(None, eight));
        // Steady-state record reads/writes with small jitter skip setsockopt.
        assert!(!SocketTimeouts::should_update(
            Some(eight),
            Duration::from_millis(7_950)
        ));
        assert!(!SocketTimeouts::should_update(
            Some(Duration::from_millis(7_950)),
            eight
        ));
        // Stepping up from handshake timeout (5s) to record timeout (8s) updates.
        assert!(SocketTimeouts::should_update(Some(five), eight));
        // Slow-loris stall draining >250ms lowers timeout.
        assert!(SocketTimeouts::should_update(
            Some(eight),
            Duration::from_millis(7_700)
        ));
        // Short deadline tightens accurately as remaining halves.
        assert!(SocketTimeouts::should_update(
            Some(Duration::from_millis(100)),
            Duration::from_millis(40)
        ));
    }

    #[test]
    fn concurrent_incoming_authentication_not_blocked_by_stalled_peer() {
        use std::sync::Arc;

        let listener = loopback();
        let addr = listener.local_addr().unwrap();
        let relay = Arc::new(Identity::generate().unwrap());
        let relay_key = relay.public_key();
        let good_client = Identity::generate().unwrap();
        let good_key = good_client.public_key();

        let relay_dir = tempfile::tempdir().unwrap();
        let client_dir = tempfile::tempdir().unwrap();
        let item = crate::board::Board::new(client_dir.path().to_path_buf())
            .add(b"delivered while peer stalled", false)
            .unwrap();

        let relay_feed = relay_dir.path().to_path_buf();
        let server = thread::spawn(move || {
            let mut workers = Vec::new();
            for _ in 0..2 {
                let (socket, _) = listener.accept().unwrap();
                let incoming = Incoming { socket };
                let relay = Arc::clone(&relay);
                let feed = relay_feed.clone();
                workers.push(thread::spawn(move || {
                    if let Ok(mut stream) = incoming.authenticate(&relay, &[good_key]) {
                        let _ = crate::replica::exchange(
                            feed,
                            &mut stream,
                            crate::replica::Role::Responder,
                        );
                    }
                }));
            }
            workers
        });

        // Stalled unauthenticated TCP client connects first and sends nothing.
        let _stalled = TcpStream::connect(addr).unwrap();

        // Legitimate client connects second and must complete exchange quickly (<2s),
        // without waiting for the stalled peer's 5s HANDSHAKE_TIMEOUT.
        let started = Instant::now();
        let socket = TcpStream::connect(addr).unwrap();
        let mut session =
            authenticate(socket, &good_client, Handshake::Initiator(relay_key)).unwrap();
        crate::replica::exchange(
            client_dir.path().to_path_buf(),
            &mut session,
            crate::replica::Role::Initiator,
        )
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "legitimate peer was delayed by stalled peer: {:?}",
            started.elapsed()
        );
        assert_eq!(
            crate::board::Board::new(relay_dir.path().to_path_buf())
                .read(&item.id)
                .unwrap(),
            b"delivered while peer stalled"
        );

        // Close stalled socket so the server worker exits immediately.
        drop(_stalled);
        for worker in server.join().unwrap() {
            worker.join().unwrap();
        }
    }
}
