//! A relay Kerno owns between the driver and the server (K89, D-155): the
//! driver connects to it on 127.0.0.1, it connects to the server (or to an
//! SSH tunnel's entrance), and it forwards whole TNS packets. Owning the
//! socket lets Kerno stop a running statement without any privilege: it
//! writes Oracle's interrupt marker between two packets of the driver's, as
//! the driver itself does on its call timeout; and it can close the socket,
//! which returns the driver's call at once.
//!
//! oracledb 26.0.0-beta.6 has no cancel callable from another thread (every
//! call holds the client's lock) and no out-of-band break; the request to
//! its authors is in D-155. With a `Connection::cancel()` this relay goes.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// TNS packet types the relay reads.
const ACCEPT: u8 = 2;
const REDIRECT: u8 = 5;
const MARKER: u8 = 12;

/// The interrupt marker (type 12, data `1 0 3`) with the 4-byte length the
/// driver uses once the connection is accepted (`transport.rs`).
const INTERRUPT: [u8; 11] = [0, 0, 0, 11, MARKER, 0, 0, 0, 1, 0, 3];

/// The largest packet the relay forwards: Oracle's session data unit is at
/// most 2 MiB; a length past this is no TNS stream, and the relay closes
/// rather than misframe it.
const MAX_PACKET: usize = 16 * 1024 * 1024;

/// A packet's header: 8 bytes, its length first (2 bytes before the
/// connection is accepted, 4 after).
const HEADER: usize = 8;

/// How many times, a millisecond apart, an interrupt that met the
/// forwarding thread's lock tries again ([`Relay::interrupt`]).
const INTERRUPT_TRIES: u32 = 20;

/// Reads a stream of TNS packets as it comes, in pieces of any size, and
/// says where packets end.
#[derive(Debug, Default)]
pub(crate) struct Framer {
    /// The bytes of the header being read.
    header: Vec<u8>,
    /// Bytes of the current packet still to come after its header.
    remaining: usize,
    /// Lengths are 4 bytes (the connection was accepted).
    wide: bool,
    /// The type of the packet being read, once its header is in.
    pub kind: Option<u8>,
}

/// A stream that is not TNS: the relay closes the connection.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Malformed(pub usize);

impl Framer {
    /// Whether the stream stands between two packets.
    pub fn at_boundary(&self) -> bool {
        self.remaining == 0 && self.header.is_empty()
    }

    /// Switches to 4-byte lengths, after the server's `ACCEPT`.
    pub fn widen(&mut self) {
        self.wide = true;
    }

    /// Takes the next bytes; returns how many of them belong to the packet
    /// under way (all of them, or up to its end), so that a caller can stop
    /// at each end. `Ok(0)` only for an empty `bytes`.
    pub fn take(&mut self, bytes: &[u8]) -> Result<usize, Malformed> {
        let mut used = 0;
        while used < bytes.len() {
            if self.remaining > 0 {
                let n = self.remaining.min(bytes.len() - used);
                self.remaining -= n;
                used += n;
                if self.remaining == 0 {
                    return Ok(used);
                }
                continue;
            }
            // A header, byte by byte until it is whole.
            let need = HEADER - self.header.len();
            let n = need.min(bytes.len() - used);
            self.header.extend_from_slice(&bytes[used..used + n]);
            used += n;
            if self.header.len() < HEADER {
                return Ok(used);
            }
            let length = match self.wide {
                true => u32::from_be_bytes([
                    self.header[0],
                    self.header[1],
                    self.header[2],
                    self.header[3],
                ]) as usize,
                false => usize::from(u16::from_be_bytes([self.header[0], self.header[1]])),
            };
            if !(HEADER..=MAX_PACKET).contains(&length) {
                return Err(Malformed(length));
            }
            self.kind = Some(self.header[4]);
            self.header.clear();
            self.remaining = length - HEADER;
            if self.remaining == 0 {
                return Ok(used);
            }
        }
        Ok(used)
    }
}

/// The client-to-server side, shared by the forwarding thread and the one
/// that interrupts: the marker is written by whoever holds it, and only
/// between two packets.
struct Upstream {
    server: TcpStream,
    framer: Framer,
    /// An interrupt asked while the client was sending a packet: written at
    /// its end.
    pending: bool,
    /// Markers written since [`Relay::take_sent`].
    sent: bool,
}

/// Why the relay cannot interrupt: its connection was redirected
/// elsewhere, or it is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unavailable {
    Redirected,
    Closed,
}

/// One relayed connection.
pub(crate) struct Relay {
    /// Where the driver connects.
    pub address: SocketAddr,
    upstream: Arc<Mutex<Option<Upstream>>>,
    client: Arc<Mutex<Option<TcpStream>>>,
    /// The server redirected the client (to another address the relay does
    /// not serve).
    redirected: Arc<AtomicBool>,
    /// The server accepted the connection: lengths are 4 bytes.
    accepted: Arc<AtomicBool>,
    /// Closed by Kerno: a connection that comes after is not relayed.
    closed: Arc<AtomicBool>,
    /// The server's socket, shut down by [`Relay::close`] without the lock
    /// the forwarding thread holds while it writes (it may wait there on a
    /// server that stopped reading: review of K89).
    server: TcpStream,
    /// The listener took its one connection: nothing is left to wake.
    taken: Arc<AtomicBool>,
    /// An interrupt asked while the forwarding thread held the stream (it
    /// writes the marker at the next packet's end): asking never waits on
    /// its write.
    asked: Arc<AtomicBool>,
    /// A second connection was waiting when the first was taken: both were
    /// refused ([`admit`]).
    contested: Arc<AtomicBool>,
}

/// Takes the listener's one connection, or `None` when another was already
/// waiting behind it: the driver's cannot be told from the other, so both
/// are refused, as Kerno's SSH tunnel does with its one-shot port
/// (`Tunnel::forward_once`, D-161). Another local process that connects
/// before the driver does takes the slot; the driver's connect then fails,
/// so the theft is noticed, and that process holds a raw pipe to the
/// database listener, where it must still log in.
pub(crate) fn admit(listener: &TcpListener) -> io::Result<Option<TcpStream>> {
    let (client, _) = listener.accept()?;
    listener.set_nonblocking(true)?;
    let second = listener.accept();
    listener.set_nonblocking(false)?;
    match second {
        Ok(_) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            client.set_nonblocking(false)?;
            Ok(Some(client))
        }
        Err(error) => Err(error),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Relay {
    /// Connects to `upstream` (so that a refused port or a timeout is the
    /// system's own error), then listens on 127.0.0.1 for the driver's one
    /// connection and relays it there. `follow_redirect`: whether a
    /// listener's `REDIRECT` reaches the driver, which then connects to the
    /// address it names on its own, past the relay; through an SSH tunnel it
    /// would leave the tunnel, so it is refused there ([`Relay::redirected`]).
    pub fn start(
        upstream: SocketAddr,
        timeout: Duration,
        follow_redirect: bool,
    ) -> io::Result<Relay> {
        let server = TcpStream::connect_timeout(&upstream, timeout)?;
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let address = listener.local_addr()?;
        let server_shutdown = server.try_clone()?;
        let relay = Relay {
            address,
            upstream: Arc::new(Mutex::new(None)),
            client: Arc::new(Mutex::new(None)),
            redirected: Arc::new(AtomicBool::new(false)),
            accepted: Arc::new(AtomicBool::new(false)),
            closed: Arc::new(AtomicBool::new(false)),
            asked: Arc::new(AtomicBool::new(false)),
            server: server_shutdown,
            taken: Arc::new(AtomicBool::new(false)),
            contested: Arc::new(AtomicBool::new(false)),
        };
        let (shared, client_slot) = (relay.upstream.clone(), relay.client.clone());
        let (redirected, accepted) = (relay.redirected.clone(), relay.accepted.clone());
        let (closed, taken) = (relay.closed.clone(), relay.taken.clone());
        let (asked, contested) = (relay.asked.clone(), relay.contested.clone());
        std::thread::Builder::new()
            .name("kerno-oracle-relay".into())
            .spawn(move || {
                // One connection, then the listener is gone. A driver that
                // never comes leaves this thread waiting until the session
                // drops the relay (`close` connects to wake it).
                let admitted = admit(&listener);
                taken.store(true, Ordering::Release);
                drop(listener);
                let client = match admitted {
                    Ok(Some(client)) => client,
                    Ok(None) => {
                        contested.store(true, Ordering::Release);
                        let _ = server.shutdown(Shutdown::Both);
                        return;
                    }
                    Err(_) => return,
                };
                if closed.load(Ordering::Acquire) {
                    return;
                }
                let _ = (client.set_nodelay(true), server.set_nodelay(true));
                let (Ok(server_write), Ok(client_write), Ok(client_read)) =
                    (server.try_clone(), client.try_clone(), client.try_clone())
                else {
                    return;
                };
                *lock(&shared) = Some(Upstream {
                    server: server_write,
                    framer: Framer::default(),
                    pending: false,
                    sent: false,
                });
                *lock(&client_slot) = Some(client);
                let forward_shared = shared.clone();
                let forward_accepted = accepted.clone();
                let _ = std::thread::Builder::new()
                    .name("kerno-oracle-relay-up".into())
                    .spawn(move || {
                        to_server(client_read, &forward_shared, &forward_accepted, &asked)
                    });
                to_client(
                    server,
                    client_write,
                    &accepted,
                    &redirected,
                    follow_redirect,
                );
                // The server side ended: so does the client's.
                if let Some(client) = lock(&client_slot).as_ref() {
                    let _ = client.shutdown(Shutdown::Both);
                }
            })?;
        Ok(relay)
    }

    /// Writes the interrupt marker into the client-to-server stream, now if
    /// it stands between two packets, else at the end of the packet being
    /// sent. Never waits on the network beyond one small write.
    pub fn interrupt(&self) -> Result<(), Unavailable> {
        if self.redirected.load(Ordering::Acquire) {
            return Err(Unavailable::Redirected);
        }
        if self.closed.load(Ordering::Acquire) {
            return Err(Unavailable::Closed);
        }
        if !self.accepted.load(Ordering::Acquire) {
            // Still connecting: nothing runs yet, and a marker there, in
            // the wide form, would break the connect (review of K89).
            return Ok(());
        }
        let mut guard = match self.upstream.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            // The forwarding thread is writing the client's bytes: it takes
            // the request at its next packet's end.
            Err(std::sync::TryLockError::WouldBlock) => {
                self.asked.store(true, Ordering::Release);
                // The thread may let go right after its last look at the
                // request, and the client sends nothing more while its call
                // waits: the request would then be lost (review of K89). So
                // it is tried again for a bounded while, never waiting on
                // the network: a thread stuck in a write keeps the lock, and
                // the grace closes the connection then.
                let mut tries = 0;
                loop {
                    match self.upstream.try_lock() {
                        Ok(guard) if self.asked.swap(false, Ordering::AcqRel) => break guard,
                        // The thread took the request itself.
                        Ok(_) => return Ok(()),
                        Err(_) if tries < INTERRUPT_TRIES => {
                            tries += 1;
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        Err(_) => return Ok(()),
                    }
                }
            }
        };
        let Some(upstream) = guard.as_mut() else {
            return Err(Unavailable::Closed);
        };
        if upstream.framer.at_boundary() {
            upstream
                .server
                .write_all(&INTERRUPT)
                .map_err(|_| Unavailable::Closed)?;
            upstream.sent = true;
        } else {
            upstream.pending = true;
        }
        Ok(())
    }

    /// Whether a marker was written since the last call, which then forgets
    /// it; a marker still waiting for a packet's end is dropped (the call it
    /// was for has ended).
    pub fn take_sent(&self) -> bool {
        self.asked.store(false, Ordering::Release);
        match lock(&self.upstream).as_mut() {
            Some(upstream) => {
                upstream.pending = false;
                std::mem::take(&mut upstream.sent)
            }
            None => false,
        }
    }

    /// Whether the server redirected the connection away from the relay.
    pub fn redirected(&self) -> bool {
        self.redirected.load(Ordering::Acquire)
    }

    /// Whether two local connections reached the relay's port and both
    /// were refused ([`admit`]).
    pub fn contested(&self) -> bool {
        self.contested.load(Ordering::Acquire)
    }

    /// Closes both sockets: the driver's call returns at once (its
    /// connection is then dead), the server ends the statement on its own.
    /// Never waits: the forwarding thread may hold the stream's lock in a
    /// write the server does not read (review of K89), so the socket is
    /// shut down through a clone of its own, and the thread lets go.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let _ = self.server.shutdown(Shutdown::Both);
        if let Ok(mut upstream) = self.upstream.try_lock() {
            upstream.take();
        }
        // Shut down and let go of: while this copy stays open, Linux keeps
        // taking the driver's bytes into the socket's buffer, and a driver
        // in the middle of a large write waits there for ever (macOS throws
        // them away). Closed, with the threads' copies, the driver's write
        // fails at once.
        if let Some(client) = lock(&self.client).take() {
            let _ = client.shutdown(Shutdown::Both);
        }
        // Wake a listener nobody connected to.
        if !self.taken.load(Ordering::Acquire) {
            let _ = TcpStream::connect_timeout(&self.address, Duration::from_millis(100));
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.close();
    }
}

/// Client to server, packet by packet, a pending marker written at the
/// first end of a packet.
fn to_server(
    mut client: TcpStream,
    shared: &Mutex<Option<Upstream>>,
    accepted: &AtomicBool,
    asked: &AtomicBool,
) {
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = match client.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        let mut guard = lock(shared);
        let Some(upstream) = guard.as_mut() else {
            break;
        };
        // Before the server's `ACCEPT` nothing runs and no marker is
        // written (2-byte lengths: Kerno's 4-byte marker would break them).
        let accepted = accepted.load(Ordering::Acquire);
        if accepted {
            upstream.framer.widen();
        }
        let mut at = 0;
        let mut broken = false;
        while at < read {
            let part = match upstream.framer.take(&buffer[at..read]) {
                Ok(part) => part,
                Err(_) => {
                    broken = true;
                    break;
                }
            };
            if upstream.server.write_all(&buffer[at..at + part]).is_err() {
                broken = true;
                break;
            }
            at += part;
            if accepted && asked.swap(false, Ordering::AcqRel) {
                upstream.pending = true;
            }
            if upstream.pending && upstream.framer.at_boundary() {
                upstream.pending = false;
                if upstream.server.write_all(&INTERRUPT).is_err() {
                    broken = true;
                    break;
                }
                upstream.sent = true;
            }
        }
        if broken {
            let _ = upstream.server.shutdown(Shutdown::Both);
            *guard = None;
            break;
        }
    }
    if let Some(upstream) = lock(shared).as_ref() {
        let _ = upstream.server.shutdown(Shutdown::Write);
    }
}

/// Server to client: framed until the server accepts the connection (to
/// see its `ACCEPT` and a `REDIRECT`), then copied as it comes.
fn to_client(
    mut server: TcpStream,
    mut client: TcpStream,
    accepted: &AtomicBool,
    redirected: &AtomicBool,
    follow_redirect: bool,
) {
    let mut framer = Framer::default();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = match server.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        if !accepted.load(Ordering::Acquire) {
            let mut at = 0;
            while at < read {
                let Ok(part) = framer.take(&buffer[at..read]) else {
                    let _ = server.shutdown(Shutdown::Both);
                    return;
                };
                at += part;
                if framer.at_boundary() {
                    match framer.kind {
                        // From now on both sides use 4-byte lengths; the
                        // client reads this packet before it sends again.
                        Some(ACCEPT) => accepted.store(true, Ordering::Release),
                        Some(REDIRECT) => {
                            redirected.store(true, Ordering::Release);
                            if !follow_redirect {
                                // Nothing of it reaches the driver, which
                                // would connect past the tunnel.
                                let _ = server.shutdown(Shutdown::Both);
                                let _ = client.shutdown(Shutdown::Both);
                                return;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if client.write_all(&buffer[..read]).is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A packet of `length` bytes in all (header included), its length
    /// written in `wide` or narrow form.
    fn packet(kind: u8, length: usize, wide: bool) -> Vec<u8> {
        let mut bytes = match wide {
            true => (length as u32).to_be_bytes().to_vec(),
            false => {
                let mut narrow = (length as u16).to_be_bytes().to_vec();
                narrow.extend([0, 0]);
                narrow
            }
        };
        bytes.extend([kind, 0, 0, 0]);
        bytes.extend((HEADER..length).map(|at| at as u8));
        bytes
    }

    /// Where a framer finds the ends of packets in `stream`, fed in pieces
    /// of `piece` bytes.
    fn ends(stream: &[u8], piece: usize, wide: bool) -> Vec<usize> {
        let mut framer = Framer::default();
        if wide {
            framer.widen();
        }
        let mut ends = Vec::new();
        let mut at = 0;
        while at < stream.len() {
            let chunk = &stream[at..(at + piece).min(stream.len())];
            let mut used = 0;
            while used < chunk.len() {
                used += framer.take(&chunk[used..]).unwrap();
                if framer.at_boundary() {
                    ends.push(at + used);
                }
            }
            at += chunk.len();
        }
        ends
    }

    #[test]
    fn packets_end_where_their_length_says_in_every_split_read() {
        for wide in [false, true] {
            let mut stream = packet(6, 8, wide);
            stream.extend(packet(6, 300, wide));
            stream.extend(packet(MARKER, 11, wide));
            stream.extend(packet(6, 9, wide));
            let expected = vec![8, 308, 319, 328];
            for piece in 1..=stream.len() {
                assert_eq!(ends(&stream, piece, wide), expected, "{wide} {piece}");
            }
        }
    }

    /// A packet cut at every offset: the framer is between two packets
    /// only at its end, never inside it (a marker never lands there).
    #[test]
    fn a_packet_cut_anywhere_is_never_a_boundary_inside() {
        let stream = packet(6, 4096, true);
        for cut in 1..stream.len() {
            let mut framer = Framer::default();
            framer.widen();
            let mut used = 0;
            while used < cut {
                used += framer.take(&stream[used..cut]).unwrap();
            }
            assert!(!framer.at_boundary(), "{cut}");
            let mut rest = cut;
            while rest < stream.len() {
                rest += framer.take(&stream[rest..]).unwrap();
            }
            assert!(framer.at_boundary());
        }
    }

    #[test]
    fn a_length_no_tns_stream_has_is_refused() {
        let mut framer = Framer::default();
        framer.widen();
        let huge = [0xff, 0xff, 0xff, 0xff, 6, 0, 0, 0];
        assert_eq!(framer.take(&huge), Err(Malformed(u32::MAX as usize)));
        let mut framer = Framer::default();
        assert_eq!(framer.take(&[0, 3, 0, 0, 6, 0, 0, 0]), Err(Malformed(3)));
        // The marker Kerno writes is one whole packet of the wide form.
        let mut framer = Framer::default();
        framer.widen();
        assert_eq!(framer.take(&INTERRUPT), Ok(INTERRUPT.len()));
        assert!(framer.at_boundary());
        assert_eq!(framer.kind, Some(MARKER));
    }

    /// On real sockets: a Stop asked while the client is half way through a
    /// packet is written right after that packet, never inside it; asked
    /// between packets, at once.
    #[test]
    fn a_marker_waits_for_the_packet_the_client_is_sending() {
        use std::io::{Read as _, Write as _};
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let relay =
            Relay::start(server.local_addr().unwrap(), Duration::from_secs(5), true).unwrap();
        let mut client = TcpStream::connect(relay.address).unwrap();
        let (mut upstream, _) = server.accept().unwrap();
        upstream
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        // The server accepts: lengths are 4 bytes from now on.
        upstream.write_all(&packet(ACCEPT, 8, false)).unwrap();
        let mut accept = [0u8; 8];
        client.read_exact(&mut accept).unwrap();
        let data = packet(6, 300, true);
        client.write_all(&data[..100]).unwrap();
        let mut got = vec![0u8; 100];
        upstream.read_exact(&mut got).unwrap();
        relay.interrupt().unwrap();
        let mut more = [0u8; 1];
        assert!(
            upstream.read(&mut more).is_err(),
            "a marker inside a packet"
        );
        client.write_all(&data[100..]).unwrap();
        let mut rest = vec![0u8; 200 + INTERRUPT.len()];
        upstream.read_exact(&mut rest).unwrap();
        assert_eq!(&rest[..200], &data[100..]);
        assert_eq!(&rest[200..], &INTERRUPT);
        assert!(relay.take_sent());
        // Between packets: at once.
        relay.interrupt().unwrap();
        let mut marker = [0u8; INTERRUPT.len()];
        upstream.read_exact(&mut marker).unwrap();
        assert_eq!(marker, INTERRUPT);
        // A pending one the call no longer needs is dropped.
        client.write_all(&data[..10]).unwrap();
        let mut got = [0u8; 10];
        upstream.read_exact(&mut got).unwrap();
        relay.interrupt().unwrap();
        assert!(relay.take_sent());
        client.write_all(&data[10..]).unwrap();
        let mut rest = vec![0u8; 290];
        upstream.read_exact(&mut rest).unwrap();
        assert!(
            upstream.read(&mut more).is_err(),
            "a dropped marker was written"
        );
        // While the forwarding thread holds the stream (here, the test does),
        // asking waits for nothing; the thread writes it after its packet.
        let held = relay.upstream.lock().unwrap();
        let asked = std::time::Instant::now();
        relay.interrupt().unwrap();
        // Its bounded tries (twenty pauses of 1 ms), which a busy machine
        // stretches (GitHub's macOS runner took over 100 ms): what is checked
        // is that it comes back, far from the grace's seconds.
        assert!(asked.elapsed() < Duration::from_secs(2));
        drop(held);
        client.write_all(&data).unwrap();
        let mut rest = vec![0u8; 300 + INTERRUPT.len()];
        upstream.read_exact(&mut rest).unwrap();
        assert_eq!(&rest[300..], &INTERRUPT);
        relay.close();
    }

    /// A relay, its server side and its driver side, connected.
    fn relayed(follow_redirect: bool) -> (Relay, TcpStream, TcpStream) {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let relay = Relay::start(
            server.local_addr().unwrap(),
            Duration::from_secs(5),
            follow_redirect,
        )
        .unwrap();
        let client = TcpStream::connect(relay.address).unwrap();
        let (upstream, _) = server.accept().unwrap();
        upstream
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        (relay, upstream, client)
    }

    /// A Stop asked while the driver is still connecting writes nothing,
    /// then or later: the connect's packets have 2-byte lengths, and a marker
    /// there breaks it (review of K89: a Stop asked while the forwarding
    /// thread held the stream was written after the CONNECT packet).
    #[test]
    fn no_marker_before_the_server_accepts() {
        use std::io::{Read as _, Write as _};
        let (relay, mut upstream, mut client) = relayed(true);
        while lock(&relay.upstream).is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let held = relay.upstream.lock().unwrap();
        relay.interrupt().unwrap();
        drop(held);
        let connect = packet(1, 60, false);
        client.write_all(&connect).unwrap();
        let mut got = vec![0u8; 60];
        upstream.read_exact(&mut got).unwrap();
        assert_eq!(got, connect);
        let mut more = [0u8; 1];
        assert!(upstream.read(&mut more).is_err(), "a marker in the connect");
        // Nor after the accept: the ask was not kept for later.
        upstream.write_all(&packet(ACCEPT, 8, false)).unwrap();
        let mut accept = [0u8; 8];
        client.read_exact(&mut accept).unwrap();
        let data = packet(6, 100, true);
        client.write_all(&data).unwrap();
        let mut got = vec![0u8; 100];
        upstream.read_exact(&mut got).unwrap();
        assert!(upstream.read(&mut more).is_err(), "a stale marker");
        assert!(!relay.take_sent());
    }

    /// `close` returns at once even while the forwarding thread is stuck in
    /// a write to a server that stopped reading, holding the stream's lock
    /// (review of K89: it waited on that lock, a Tokio worker with it, for as
    /// long as the system kept the dead connection).
    #[test]
    fn close_never_waits_on_a_server_that_stopped_reading() {
        use std::io::{Read as _, Write as _};
        let (relay, mut upstream, mut client) = relayed(true);
        upstream.write_all(&packet(ACCEPT, 8, false)).unwrap();
        let mut accept = [0u8; 8];
        client.read_exact(&mut accept).unwrap();
        // The server reads nothing more: the driver's large request fills
        // every buffer and the forwarding thread waits in its write.
        let (wrote, written) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let data = packet(6, 1024 * 1024, true);
            for _ in 0..64 {
                if client.write_all(&data).is_err() {
                    break;
                }
            }
            let _ = wrote.send(());
        });
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            relay.upstream.try_lock().is_err(),
            "the forwarding thread is not waiting in its write"
        );
        let relay = Arc::new(relay);
        let (done, closed) = std::sync::mpsc::channel();
        let closing = relay.clone();
        std::thread::spawn(move || {
            closing.close();
            let _ = done.send(());
        });
        assert!(
            closed.recv_timeout(Duration::from_secs(2)).is_ok(),
            "close waited"
        );
        assert_eq!(relay.interrupt(), Err(Unavailable::Closed));
        // The driver's own write ends too, with the relay still alive (on
        // Linux it waited for ever on the socket `close` had kept open).
        assert!(
            written.recv_timeout(Duration::from_secs(10)).is_ok(),
            "the driver's write still waits after close"
        );
        drop(upstream);
    }

    /// A listener's `REDIRECT` reaches the driver on plain TCP (it then
    /// connects to the address named, past the relay), and never through an
    /// SSH tunnel, where that address would be reached outside the tunnel
    /// (review of K89): the driver's connection is closed instead.
    #[test]
    fn a_redirect_is_refused_through_a_tunnel() {
        use std::io::{Read as _, Write as _};
        let address = b"(ADDRESS=(PROTOCOL=TCP)(HOST=10.0.0.9)(PORT=1521))\0(CONNECT_DATA=)";
        let mut redirect = packet(REDIRECT, 10, false);
        redirect[8..10].copy_from_slice(&(address.len() as u16).to_be_bytes());
        let mut data = (8 + 2 + address.len() as u16).to_be_bytes().to_vec();
        data.extend([0, 0, 6, 0, 0, 0, 0, 0]);
        data.extend(address);
        let mut answer = redirect.clone();
        answer.extend(&data);
        for follow in [true, false] {
            let (relay, mut upstream, mut client) = relayed(follow);
            client.write_all(&packet(1, 60, false)).unwrap();
            let mut connect = vec![0u8; 60];
            upstream.read_exact(&mut connect).unwrap();
            upstream.write_all(&answer).unwrap();
            let mut got = vec![0u8; answer.len()];
            match follow {
                true => {
                    client.read_exact(&mut got).unwrap();
                    assert_eq!(got, answer);
                }
                false => assert_eq!(
                    client.read(&mut got).ok(),
                    Some(0),
                    "the redirect reached the driver"
                ),
            }
            assert!(relay.redirected(), "{follow}");
            relay.close();
        }
    }

    /// The relay's port takes one connection; when a second is already
    /// waiting behind it, both are refused, as the SSH tunnel's one-shot port
    /// does (D-161: another local program racing the driver).
    #[test]
    fn a_second_waiting_connection_refuses_both() {
        use std::io::Read as _;
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let mut first = TcpStream::connect(address).unwrap();
        let mut second = TcpStream::connect(address).unwrap();
        // The kernel queues a connection once the handshake's last packet is
        // in, a moment after `connect` returns on loopback.
        std::thread::sleep(Duration::from_millis(100));
        assert!(admit(&listener).unwrap().is_none(), "a contested port");
        for stream in [&mut first, &mut second] {
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut byte = [0u8; 1];
            assert!(
                matches!(stream.read(&mut byte), Ok(0) | Err(_)),
                "a refused connection stays open"
            );
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let _alone = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        assert!(
            admit(&listener).unwrap().is_some(),
            "one connection is taken"
        );
    }

    /// The narrow lengths of the connect negotiation, then the wide ones
    /// once the server accepted: the switch happens between packets.
    #[test]
    fn lengths_widen_after_the_accept() {
        let mut stream = packet(1, 60, false);
        let wide = packet(6, 70_000, true);
        stream.extend(&wide);
        let mut framer = Framer::default();
        let first = framer.take(&stream).unwrap();
        assert_eq!(first, 60);
        assert!(framer.at_boundary());
        framer.widen();
        let mut at = first;
        while at < stream.len() {
            at += framer.take(&stream[at..]).unwrap();
        }
        assert!(framer.at_boundary());
        assert_eq!(wide.len(), 70_000);
    }
}
