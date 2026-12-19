use crate::State;
use feral::{
    replica::{self, Role},
    transport::{self, Identity, Pairing},
};
use rune::AppHandle;
use rustix::fs::{Mode, OFlags};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    sync::mpsc,
    time::Duration,
};

const ACTIVE_CADENCE: [u64; 5] = [2, 2, 4, 6, 10];
const HIDDEN_CADENCE: [u64; 5] = [4, 8, 12, 16, 20];
const MAX_OFFLINE_BACKOFF: u64 = 30;

fn identity(dir: &Path) -> io::Result<Identity> {
    Identity::load_or_create(&dir.join("identity"))
}

fn relay(dir: &Path) -> io::Result<Pairing> {
    fs::read_to_string(dir.join("relay.pub"))?.trim().parse()
}

fn exchange(id: &Identity, peer: &Pairing, dir: &Path) -> io::Result<bool> {
    let mut stream = transport::dial(id, peer)?;
    replica::exchange(dir.join("feed"), &mut stream, Role::Initiator)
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

pub fn command(dir: &Path, arg: &str) -> io::Result<()> {
    match arg {
        "--export-device" => {
            let code = identity(dir)?.public_key();
            fs::write(dir.join("device.pub"), format!("{code}\n"))
        }
        "--pair" => {
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            let peer: Pairing = line.trim().parse()?;
            let path = dir.join("relay.pub");
            if path.exists() && peer != relay(dir)? {
                return Err(io::Error::other("A different relay is already paired."));
            }
            // Persist only after the remote identity and local enrollment both verify.
            exchange(&identity(dir)?, &peer, dir)?;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            writeln!(file, "{peer}")?;
            file.as_file().sync_all()?;
            file.persist(path)?;
            let _ = fsync_dir(dir);
            Ok(())
        }
        "--sync-once" => exchange(&identity(dir)?, &relay(dir)?, dir).map(|_| ()),
        _ => Err(io::Error::other("Unknown option.")),
    }
}

enum Signal {
    Changed(u64),
    Active(bool),
}

struct Cadence {
    quiet: usize,
    offline_retry: u64,
    active: bool,
}

impl Cadence {
    fn new() -> Self {
        Self {
            quiet: 0,
            offline_retry: 2,
            active: true,
        }
    }

    fn reset_activity(&mut self) {
        self.quiet = 0;
        self.offline_retry = 2;
    }

    fn record(&mut self, online: bool, changed: bool) -> Duration {
        if online {
            self.offline_retry = 2;
            if changed {
                self.quiet = 0;
            } else {
                self.quiet = self.quiet.saturating_add(1);
            }
            let schedule = if self.active {
                &ACTIVE_CADENCE
            } else {
                &HIDDEN_CADENCE
            };
            let idx = self.quiet.min(schedule.len() - 1);
            Duration::from_secs(schedule[idx])
        } else {
            let wait = self.offline_retry;
            self.offline_retry = (self.offline_retry * 2).min(MAX_OFFLINE_BACKOFF);
            self.quiet = 0;
            Duration::from_secs(wait)
        }
    }
}

pub struct Client {
    wake: Option<mpsc::Sender<Signal>>,
    pub address: Option<String>,
    pub status: &'static str,
    generation: u64,
}

impl Client {
    pub fn new(dir: &Path, handle: AppHandle<State>, isolated: bool) -> Self {
        let mut client = Self {
            wake: None,
            address: None,
            status: "Local only",
            generation: 0,
        };
        if isolated || !dir.join("relay.pub").exists() {
            return client;
        }
        let (wake, rx) = mpsc::channel::<Signal>();
        client.status = "Connecting…";
        client.wake = Some(wake);
        let dir = dir.to_owned();
        std::thread::spawn(move || {
            // Load identity + relay pairing off the UI thread so startup never blocks
            // on disk I/O or X25519 scalar multiplication.
            let (Ok(id), Ok(peer)) = (identity(&dir), relay(&dir)) else {
                handle.update_if(|s, _| {
                    if s.sync.status == "Check pairing" {
                        return false;
                    }
                    s.sync.status = "Check pairing";
                    true
                });
                return;
            };
            let peer_address = peer.address.to_string();
            handle.update_if(move |s, _| {
                if s.sync.address.as_deref() == Some(peer_address.as_str()) {
                    return false;
                }
                s.sync.address = Some(peer_address);
                true
            });

            // Local changes wake the worker immediately. Slow/offline relays never block the UI.
            let mut generation = 0u64;
            let mut last_reported_status: Option<&'static str> = None;
            let mut last_reported_gen = 0u64;
            let mut cadence = Cadence::new();
            loop {
                // Drain any pending signals queued before we dial.
                let mut disconnected = false;
                loop {
                    match rx.try_recv() {
                        Ok(Signal::Changed(n)) => {
                            generation = n;
                            cadence.reset_activity();
                        }
                        Ok(Signal::Active(active)) => {
                            if active && !cadence.active {
                                cadence.reset_activity();
                            }
                            cadence.active = active;
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                if disconnected {
                    break;
                }

                let result = exchange(&id, &peer, &dir);
                let changed = matches!(result, Ok(true));
                let online = result.is_ok();
                let status = if online {
                    "Up to date"
                } else {
                    "Offline · saved locally"
                };

                // Only wake the UI thread when feed data changed, status transitioned, or
                // a new local generation finished syncing — never on idle/offline steady ticks.
                let should_notify_ui = changed
                    || last_reported_status != Some(status)
                    || last_reported_gen != generation;
                if should_notify_ui {
                    last_reported_status = Some(status);
                    last_reported_gen = generation;
                    handle.update_if(move |s, _| {
                        if changed {
                            s.feed.refresh();
                        }
                        if s.sync.generation != generation || s.sync.status == status {
                            return false;
                        }
                        s.sync.status = status;
                        true
                    });
                }

                let mut wait = cadence.record(online, changed);
                loop {
                    match rx.recv_timeout(wait) {
                        Ok(Signal::Changed(n)) => {
                            generation = n;
                            cadence.reset_activity();
                            break;
                        }
                        Ok(Signal::Active(active)) => {
                            let woke = active && !cadence.active;
                            cadence.active = active;
                            if woke {
                                cadence.reset_activity();
                                break;
                            }
                            // Transitioning to hidden: keep waiting with the calmer schedule.
                            wait = Duration::from_secs(HIDDEN_CADENCE[0]);
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                    }
                }
            }
        });
        client
    }

    pub fn changed(&mut self) {
        if let Some(tx) = &self.wake {
            self.generation += 1;
            self.status = "Syncing…";
            let _ = tx.send(Signal::Changed(self.generation));
        }
    }

    pub fn set_active(&mut self, active: bool) {
        if let Some(tx) = &self.wake {
            let _ = tx.send(Signal::Active(active));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_cadence_backs_off_when_quiet_or_offline_and_resets_on_activity() {
        let mut cadence = Cadence::new();
        assert_eq!(cadence.record(true, true), Duration::from_secs(2));
        assert_eq!(cadence.record(true, false), Duration::from_secs(2));
        assert_eq!(cadence.record(true, false), Duration::from_secs(4));
        assert_eq!(cadence.record(true, false), Duration::from_secs(6));
        assert_eq!(cadence.record(true, false), Duration::from_secs(10));
        assert_eq!(cadence.record(true, false), Duration::from_secs(10));

        cadence.active = false;
        assert_eq!(cadence.record(true, false), Duration::from_secs(20));

        cadence.active = true;
        assert_eq!(cadence.record(true, true), Duration::from_secs(2));

        assert_eq!(cadence.record(false, false), Duration::from_secs(2));
        assert_eq!(cadence.record(false, false), Duration::from_secs(4));
        assert_eq!(cadence.record(false, false), Duration::from_secs(8));
        assert_eq!(cadence.record(false, false), Duration::from_secs(16));
        assert_eq!(cadence.record(false, false), Duration::from_secs(30));
        assert_eq!(cadence.record(false, false), Duration::from_secs(30));

        cadence.reset_activity();
        assert_eq!(cadence.record(false, false), Duration::from_secs(2));
    }
}
