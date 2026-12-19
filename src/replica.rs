//! Exchange the bounded feed inventory and missing immutable posts on an authenticated stream.

use std::{
    collections::BTreeSet,
    io::{self, Read, Write},
    path::PathBuf,
};

use crate::board::{Board, HISTORY_LIMIT, History, ID_BYTES, MAX_TOMBSTONES, max_bytes, parse_id};

const MAGIC: &[u8] = b"GUPIP-REPLICA\x01";
const DONE: u8 = 0x7f;
const SEND_CHUNK: usize = 60 * 1024;

#[derive(Clone, Copy)]
pub enum Role {
    Initiator,
    Responder,
}

/// The caller authenticates the peer and sets a deadline on the stream. Each receiving side
/// validates the inventory before reconciling and validates each post before publishing it.
/// Returns true if this replica stored any new posts or deletion records.
pub fn exchange(dir: PathBuf, stream: &mut (impl Read + Write), role: Role) -> io::Result<bool> {
    let board = Board::new(dir);
    let (posts, history) = board.inventory().map_err(io::Error::other)?;
    let local = Inventory {
        posts: posts.into_iter().collect(),
        history,
    };
    let remote = match role {
        Role::Initiator => {
            local.send(stream)?;
            Inventory::receive(stream)?
        }
        Role::Responder => {
            let remote = Inventory::receive(stream)?;
            local.send(stream)?;
            remote
        }
    };
    let mut history = local.history.clone();
    history.merge(&remote.history);
    let wanted = local
        .posts
        .union(&remote.posts)
        .filter(|id| !history.hides(id))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .rev()
        .take(HISTORY_LIMIT)
        .collect::<Vec<_>>();
    let preserve_oldest = wanted.last().copied().map(String::as_str);
    let outgoing = wanted
        .iter()
        .copied()
        .filter(|id| !remote.posts.contains(*id));
    let incoming = wanted
        .iter()
        .copied()
        .filter(|id| !local.posts.contains(*id));
    let mut changed = board
        .merge_history(&remote.history, preserve_oldest)
        .map_err(io::Error::other)?;
    match role {
        Role::Initiator => {
            send_posts(&board, stream, outgoing)?;
            changed |= receive_posts(&board, stream, incoming)?;
        }
        Role::Responder => {
            changed |= receive_posts(&board, stream, incoming)?;
            send_posts(&board, stream, outgoing)?;
        }
    }
    stream.write_all(&[DONE])?;
    stream.flush()?;
    if read_u8(stream)? != DONE {
        return Err(invalid("Invalid feed completion marker."));
    }
    Ok(changed)
}

struct Inventory {
    posts: BTreeSet<String>,
    history: History,
}

impl Inventory {
    fn send(&self, stream: &mut impl Write) -> io::Result<()> {
        let count = self.history.deleted.len();
        let mut frame =
            Vec::with_capacity(MAGIC.len() + 6 + ID_BYTES * (self.posts.len() + count + 1));
        frame.extend(MAGIC);
        frame.push(self.posts.len() as u8);
        for id in &self.posts {
            frame.extend(id.as_bytes());
        }
        if let Some(cutoff) = &self.history.cutoff {
            frame.push(1);
            frame.extend(cutoff.as_bytes());
        } else {
            frame.push(0);
        }
        frame.extend((count as u32).to_be_bytes());
        for id in &self.history.deleted {
            frame.extend(id.as_bytes());
        }
        stream.write_all(&frame)?;
        stream.flush()
    }

    fn receive(stream: &mut impl Read) -> io::Result<Self> {
        let mut magic = [0; MAGIC.len()];
        stream.read_exact(&mut magic)?;
        if magic != MAGIC {
            return Err(invalid("Incompatible feed protocol."));
        }
        let count = read_u8(stream)? as usize;
        if count > HISTORY_LIMIT {
            return Err(invalid("Peer sent too many active feed items."));
        }
        let posts = read_ids(stream, count)?;
        let cutoff = match read_u8(stream)? {
            0 => None,
            1 => Some(read_id(stream)?),
            _ => return Err(invalid("Invalid feed eviction marker.")),
        };
        let count = read_u32(stream)? as usize;
        if count > MAX_TOMBSTONES {
            return Err(invalid("Peer sent too many deleted feed items."));
        }
        let deleted = read_ids(stream, count)?;
        let history = History { cutoff, deleted };
        if posts.iter().any(|id| history.hides(id)) {
            return Err(invalid("Peer advertised a deleted feed item."));
        }
        Ok(Self { posts, history })
    }
}

fn write_buffered(stream: &mut impl Write, buf: &mut Vec<u8>, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        if buf.is_empty() && data.len() >= SEND_CHUNK {
            let (chunk, rest) = data.split_at(SEND_CHUNK);
            stream.write_all(chunk)?;
            data = rest;
            continue;
        }
        if buf.capacity() < SEND_CHUNK {
            buf.reserve(SEND_CHUNK - buf.len());
        }
        let take = (SEND_CHUNK - buf.len()).min(data.len());
        buf.extend_from_slice(&data[..take]);
        data = &data[take..];
        if buf.len() == SEND_CHUNK {
            stream.write_all(buf)?;
            buf.clear();
        }
    }
    Ok(())
}

fn send_posts<'a>(
    board: &Board,
    stream: &mut impl Write,
    ids: impl Iterator<Item = &'a String>,
) -> io::Result<()> {
    let mut buf = Vec::new();
    for id in ids {
        // A post removed while we exchange inventories is no longer available to send.
        let data = board.read(id).unwrap_or_default();
        write_buffered(stream, &mut buf, &(data.len() as u32).to_be_bytes())?;
        write_buffered(stream, &mut buf, &data)?;
    }
    if !buf.is_empty() {
        stream.write_all(&buf)?;
    }
    stream.flush()
}

fn receive_posts<'a>(
    board: &Board,
    stream: &mut impl Read,
    ids: impl Iterator<Item = &'a String>,
) -> io::Result<bool> {
    let mut changed = false;
    let mut data = Vec::new();
    for id in ids {
        let (_, is_image) = parse_id(id).map_err(invalid)?;
        let size = read_u32(stream)? as usize;
        if size == 0 {
            continue;
        }
        if size > max_bytes(is_image) {
            return Err(invalid("Peer sent an oversized feed item."));
        }
        data.resize(size, 0);
        stream.read_exact(&mut data)?;
        changed |= board.import(id, &data).map_err(invalid)?;
    }
    Ok(changed)
}

fn read_id(stream: &mut impl Read) -> io::Result<String> {
    let mut raw = [0; ID_BYTES];
    stream.read_exact(&mut raw)?;
    let id = std::str::from_utf8(&raw).map_err(invalid)?;
    parse_id(id).map_err(invalid)?;
    Ok(id.to_owned())
}

fn read_ids(stream: &mut impl Read, count: usize) -> io::Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    for _ in 0..count {
        if !ids.insert(read_id(stream)?) {
            return Err(invalid("Duplicate feed item ID."));
        }
    }
    Ok(ids)
}

fn read_u8(stream: &mut impl Read) -> io::Result<u8> {
    let mut bytes = [0; 1];
    stream.read_exact(&mut bytes)?;
    Ok(bytes[0])
}

fn read_u32(stream: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    stream.read_exact(&mut bytes)?;
    Ok(u32::from_be_bytes(bytes))
}

fn invalid(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Cursor, os::unix::net::UnixStream, path::Path, time::Duration};

    fn synchronize(first: &Path, second: &Path) -> (bool, bool) {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        for socket in [&client, &server] {
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(3)))
                .unwrap();
        }
        std::thread::scope(|scope| {
            let response =
                scope.spawn(|| exchange(second.to_owned(), &mut server, Role::Responder));
            let request = exchange(first.to_owned(), &mut client, Role::Initiator);
            (request.unwrap(), response.join().unwrap().unwrap())
        })
    }

    #[test]
    fn copies_both_ways_and_recovers_deletion_from_relay_after_restart() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let relay = tempfile::tempdir().unwrap();
        let first = first.path();
        let second = second.path();
        let relay = relay.path();
        let text = "Leading space  \nhttps://example.org/ Привет\n".as_bytes();
        let mut png = Cursor::new(Vec::new());
        image::RgbaImage::new(4, 3)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let paste = Board::new(first.into()).add(text, false).unwrap();
        let image = Board::new(second.into()).add(png.get_ref(), true).unwrap();
        assert_eq!(synchronize(first, relay), (false, true));
        assert_eq!(synchronize(second, relay), (true, true));
        assert_eq!(synchronize(first, relay), (true, false));
        assert_eq!(synchronize(first, relay), (false, false));
        assert_eq!(
            Board::new(first.into()).read(&image.id).unwrap(),
            png.into_inner()
        );
        assert_eq!(Board::new(second.into()).read(&paste.id).unwrap(), text);

        Board::new(second.into()).remove(&paste.id).unwrap();
        assert_eq!(synchronize(second, relay), (false, true));
        assert_eq!(synchronize(first, relay), (true, false));
        assert!(Board::new(first.into()).read(&paste.id).is_err());
        assert!(!first.join(&paste.id).exists());
        assert!(!relay.join(&paste.id).exists());
        assert!(!Board::new(first.into()).import(&paste.id, text).unwrap());
    }

    #[test]
    fn an_evicted_post_never_returns_from_an_offline_peer() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let mut initial = Board::new(first.path().into());
        let stale = initial.add(b"old", false).unwrap();
        synchronize(first.path(), second.path());
        for n in 0..HISTORY_LIMIT {
            initial.add(n.to_string().as_bytes(), false).unwrap();
        }
        drop(initial);
        assert_eq!(synchronize(second.path(), first.path()), (true, false));
        let receiver = &mut Board::new(second.path().into());
        assert_eq!(receiver.items().unwrap().len(), HISTORY_LIMIT);
        assert!(receiver.read(&stale.id).is_err());
        assert!(!receiver.import(&stale.id, b"old").unwrap());
    }

    #[test]
    fn rejects_invalid_ids_and_oversized_records_before_reading_payload() {
        let mut malformed = MAGIC.to_vec();
        malformed.push(1);
        malformed.extend([b'/'; ID_BYTES]);
        assert_eq!(
            Inventory::receive(&mut Cursor::new(malformed))
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::InvalidData
        );

        let dir = tempfile::tempdir().unwrap();
        let mut board = Board::new(dir.path().into());
        let item = board.add(b"valid", false).unwrap();
        let size = (max_bytes(false) as u32 + 1).to_be_bytes();
        let result = receive_posts(&board, &mut Cursor::new(size), [&item.id].into_iter());
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(board.items().unwrap(), vec![item]);
    }

    #[test]
    fn repeated_deletes_under_history_limit_compact_and_converge() {
        use crate::board::COMPACT_TOMBSTONES;

        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let relay = tempfile::tempdir().unwrap();

        let mut a = Board::new(first.path().to_path_buf());
        let pinned = a.add(b"pinned message", false).unwrap();
        assert_eq!(synchronize(first.path(), relay.path()), (false, true));
        assert_eq!(synchronize(second.path(), relay.path()), (true, false));

        // Perform > COMPACT_TOMBSTONES add/delete cycles while keeping < 30 active posts.
        let mut last_deleted = String::new();
        for n in 0..(COMPACT_TOMBSTONES + 25) {
            let post = a.add(format!("ephemeral-{n}").as_bytes(), false).unwrap();
            a.remove(&post.id).unwrap();
            last_deleted = post.id;
        }
        let surviving = a.add(b"still here", false).unwrap();

        synchronize(first.path(), relay.path());
        synchronize(second.path(), relay.path());
        // Fixed-point convergence: no ping-pong on subsequent syncs.
        assert_eq!(synchronize(first.path(), relay.path()), (false, false));
        assert_eq!(synchronize(second.path(), relay.path()), (false, false));

        for dir in [first.path(), second.path(), relay.path()] {
            let board = Board::new(dir.to_path_buf());
            let (ids, history) = board.inventory().unwrap();
            assert_eq!(ids, vec![surviving.id.clone(), pinned.id.clone()]);
            assert!(history.deleted.len() <= COMPACT_TOMBSTONES);
            assert!(history.hides(&last_deleted));
            assert_eq!(board.read(&pinned.id).unwrap(), b"pinned message");
        }
    }

    #[test]
    fn send_posts_coalesces_length_prefixes_and_small_records() {
        struct RecordingWriter {
            bytes: Vec<u8>,
            write_sizes: Vec<usize>,
        }
        impl Write for RecordingWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.write_sizes.push(buf.len());
                self.bytes.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let mut board = Board::new(dir.path().to_path_buf());
        let small: Vec<_> = (0..10)
            .map(|i| {
                board
                    .add(format!("message-{i:04}").as_bytes(), false)
                    .unwrap()
            })
            .collect();
        let small_ids: Vec<&String> = small.iter().map(|i| &i.id).collect();

        let mut writer = RecordingWriter {
            bytes: Vec::new(),
            write_sizes: Vec::new(),
        };
        send_posts(&board, &mut writer, small_ids.iter().copied()).unwrap();
        // All 10 small posts + length prefixes coalesce into a single write.
        assert_eq!(writer.write_sizes.len(), 1);

        let large_payload = vec![b'x'; SEND_CHUNK * 2 + 123];
        let large = board.add(&large_payload, false).unwrap();
        let mut large_writer = RecordingWriter {
            bytes: Vec::new(),
            write_sizes: Vec::new(),
        };
        send_posts(&board, &mut large_writer, [&large.id].into_iter()).unwrap();
        assert!(large_writer.write_sizes.iter().all(|&n| n > 4));
        assert_eq!(large_writer.write_sizes[0], SEND_CHUNK);

        let dest = tempfile::tempdir().unwrap();
        let dest_board = Board::new(dest.path().to_path_buf());
        assert!(
            receive_posts(
                &dest_board,
                &mut Cursor::new(&large_writer.bytes),
                [&large.id].into_iter()
            )
            .unwrap()
        );
        assert_eq!(dest_board.read(&large.id).unwrap(), large_payload);
    }
}
