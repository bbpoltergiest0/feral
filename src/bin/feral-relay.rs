//! A single private listener. The service never opens the desktops' note directory.
use feral::{
    replica::{self, Role},
    transport::{Identity, Incoming, Listener, PublicKey},
};
use rustix::io::Errno;
use std::{
    env, fs, io,
    net::Ipv4Addr,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

const MAX_CONCURRENT_CONNECTIONS: usize = 16;

struct ConnectionLimiter {
    active: Arc<AtomicUsize>,
    limit: usize,
}

struct ConnectionPermit {
    active: Arc<AtomicUsize>,
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

impl ConnectionLimiter {
    fn new(limit: usize) -> Self {
        Self {
            active: Arc::new(AtomicUsize::new(0)),
            limit,
        }
    }

    fn try_acquire(&self) -> Option<ConnectionPermit> {
        let mut current = self.active.load(Ordering::Acquire);
        loop {
            if current >= self.limit {
                return None;
            }
            match self.active.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(ConnectionPermit {
                        active: Arc::clone(&self.active),
                    });
                }
                Err(actual) => current = actual,
            }
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
enum AcceptAction {
    RetryImmediate,
    Backoff,
    Fatal,
}

fn classify_accept_error(error: &io::Error) -> AcceptAction {
    match error.kind() {
        io::ErrorKind::Interrupted
        | io::ErrorKind::WouldBlock
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::TimedOut => return AcceptAction::RetryImmediate,
        _ => {}
    }
    if let Some(errno) = Errno::from_io_error(error) {
        if errno == Errno::MFILE
            || errno == Errno::NFILE
            || errno == Errno::NOMEM
            || errno == Errno::NOBUFS
        {
            return AcceptAction::Backoff;
        }
        if errno == Errno::INTR
            || errno == Errno::AGAIN
            || errno == Errno::CONNABORTED
            || errno == Errno::CONNRESET
        {
            return AcceptAction::RetryImmediate;
        }
    }
    AcceptAction::Fatal
}

fn handle_incoming(incoming: Incoming, identity: &Identity, peers: &[PublicKey], feed: PathBuf) {
    match incoming.authenticate(identity, peers) {
        Ok(mut connection) => {
            if replica::exchange(feed, &mut connection, Role::Responder).is_err() {
                eprintln!("Feed exchange interrupted. The desktop will retry.");
            }
        }
        Err(error) if error.kind() != io::ErrorKind::PermissionDenied => {
            eprintln!("Peer handshake failed: {error}");
        }
        Err(_) => {}
    }
}

fn serve(
    listener: Listener,
    identity: Arc<Identity>,
    peers: Arc<[PublicKey]>,
    feed: PathBuf,
) -> io::Result<()> {
    let limiter = ConnectionLimiter::new(MAX_CONCURRENT_CONNECTIONS);
    loop {
        match listener.accept_raw() {
            Ok(incoming) => {
                let Some(permit) = limiter.try_acquire() else {
                    eprintln!(
                        "Relay busy ({MAX_CONCURRENT_CONNECTIONS} active connections); dropping excess connection."
                    );
                    drop(incoming);
                    continue;
                };
                let identity = Arc::clone(&identity);
                let peers = Arc::clone(&peers);
                let feed = feed.clone();
                if let Err(error) =
                    thread::Builder::new()
                        .name("feral-peer".into())
                        .spawn(move || {
                            let _permit = permit;
                            handle_incoming(incoming, &identity, &peers, feed);
                        })
                {
                    eprintln!("Could not spawn peer worker ({error}); backing off.");
                    thread::sleep(Duration::from_millis(100));
                }
            }
            Err(error) => match classify_accept_error(&error) {
                AcceptAction::RetryImmediate => continue,
                AcceptAction::Backoff => {
                    eprintln!("Relay accept temporarily limited ({error}); retrying.");
                    thread::sleep(Duration::from_millis(100));
                }
                AcceptAction::Fatal => {
                    eprintln!("Fatal relay listener error: {error}");
                    return Err(error);
                }
            },
        }
    }
}

fn main() -> io::Result<()> {
    let usage = || io::Error::other("Usage: feral-relay (init|serve) PRIVATE_IPV4 STATE_DIRECTORY");
    let mut args = env::args().skip(1);
    let command = args.next().ok_or_else(usage)?;
    let address: Ipv4Addr = args
        .next()
        .ok_or_else(usage)?
        .parse()
        .map_err(|_| usage())?;
    let dir = PathBuf::from(args.next().ok_or_else(usage)?);
    if args.next().is_some() || !matches!(command.as_str(), "init" | "serve") {
        return Err(usage());
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let identity = Identity::load_or_create(&dir.join("identity"))?;
    let pairing = identity.pairing(address)?;
    if command == "init" {
        return fs::write(dir.join("relay.pub"), format!("{pairing}\n"));
    }
    let peers: Vec<PublicKey> = fs::read_to_string(dir.join("devices"))?
        .lines()
        .filter(|s| !s.trim().is_empty())
        .map(str::parse)
        .collect::<io::Result<_>>()?;
    if peers.is_empty() {
        return Err(io::Error::other("No paired devices."));
    }
    let listener = Listener::bind(address)?;
    let feed = dir.join("feed");
    serve(listener, Arc::new(identity), Arc::from(peers), feed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_limiter_caps_concurrency_and_releases_on_drop() {
        let limiter = ConnectionLimiter::new(2);
        let first = limiter.try_acquire().expect("first permit");
        let second = limiter.try_acquire().expect("second permit");
        assert!(limiter.try_acquire().is_none());
        drop(first);
        let third = limiter.try_acquire().expect("reused permit");
        assert!(limiter.try_acquire().is_none());
        drop(second);
        drop(third);
        assert_eq!(limiter.active.load(Ordering::Acquire), 0);
    }

    #[test]
    fn classify_accept_error_distinguishes_transient_backoff_and_fatal() {
        assert_eq!(
            classify_accept_error(&io::Error::from(io::ErrorKind::Interrupted)),
            AcceptAction::RetryImmediate
        );
        assert_eq!(
            classify_accept_error(&io::Error::from(io::ErrorKind::ConnectionAborted)),
            AcceptAction::RetryImmediate
        );
        assert_eq!(
            classify_accept_error(&io::Error::from(Errno::MFILE)),
            AcceptAction::Backoff
        );
        assert_eq!(
            classify_accept_error(&io::Error::from(Errno::BADF)),
            AcceptAction::Fatal
        );
        assert_eq!(
            classify_accept_error(&io::Error::from(io::ErrorKind::PermissionDenied)),
            AcceptAction::Fatal
        );
    }
}
