//! The service behind all links. It listens on the owner's machine and passes requests that `gate`
//! lets through to the boxes. It runs inside `podman unshare`, where the owner may enter the
//! network of a box. So a box needs no part in this, and gets no way out of its network.

use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    env,
    fs::{self, File},
    io::ErrorKind,
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    os::fd::{AsFd, OwnedFd},
    path::PathBuf,
    sync::{
        Arc, OnceLock, PoisonError, Weak,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, bail, ensure};
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::{
    Request, Response, StatusCode, Version,
    body::{Bytes, Incoming},
    client,
    ext::on_informational,
    header::{CONNECTION, HeaderValue, UPGRADE},
    server,
    service::service_fn,
    upgrade::{self, OnUpgrade},
};
use hyper_util::rt::{TokioIo, TokioTimer};
use rustix::{
    net::{Shutdown, shutdown, sockopt},
    thread::{LinkNameSpaceType, move_into_link_name_space},
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Mutex, OwnedSemaphorePermit, Semaphore, watch},
    task::{AbortHandle, JoinHandle, spawn_blocking, yield_now},
    time::sleep,
};

use crate::{
    config::Places,
    gate::{self, Reason, Verdict},
    links::{LinkHost, Links, Page},
    name::BoxName,
    podman::Podman,
};

type Body = BoxBody<Bytes, hyper::Error>;

/// One page of one box at one address of this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Door {
    host: LinkHost,
    name: BoxName,
    links: Links,
    page: Page,
}

const EVERY: Duration = Duration::from_secs(2);

/// Connections that showed no key yet, to one door and to all together. Beyond this, a new one
/// replaces another. See `whom_to_send_away`.
const MAX_STRANGERS: usize = 20;
const MAX_ALL_STRANGERS: usize = 200;

/// Connections to one box that showed its key, for both pages and all addresses. A browser opens
/// six at a time to each, and more for WebSockets.
const MAX_GUESTS: usize = 64;

/// A script in a page can store almost this much in cookies, which the browser then sends with
/// every request to any box. That must not keep the owner out.
const MAX_HEADERS: usize = 1 << 20;

/// For each direction of each connection, so that no box can use up the memory of the service.
const SOCKET_BUFFER: usize = 128 << 10;

/// Compares what is open with what should be, again and again: boxes come and go, the owner
/// changes the settings, and the private network may come up long after this.
pub async fn serve(places: &Places) -> anyhow::Result<()> {
    let mut open: HashMap<SocketAddr, (Door, JoinHandle<()>)> = HashMap::new();
    // Kept while a box has them, so they are shared by all its doors and outlive a door.
    let mut seats: HashMap<BoxName, Arc<Semaphore>> = HashMap::new();
    let strangers = Arc::new(Strangers::default());
    loop {
        ensure!(!is_left_behind(), "Podman changed its user IDs, starting again");
        ensure!(!is_replaced(), "there is a new version, starting again");
        let to_read = places.clone();
        // While the name leads nowhere, such as before the private network is up, nothing changes.
        if let Ok(wanted) = spawn_blocking(move || doors(&to_read)).await? {
            let closing = open
                .extract_if(|at, (door, task)| wanted.get(at) != Some(door) || task.is_finished());
            for (_, (_, task)) in closing.collect::<Vec<_>>() {
                task.abort();
                // The port is free only once the task is gone.
                let _ = task.await;
            }
            seats.retain(|name, _| wanted.values().any(|it| it.name == *name));
            for (at, door) in wanted {
                // Tried again next time. `doctor` tells the owner about a port that is taken.
                if !open.contains_key(&at)
                    && let Ok(listener) = TcpListener::bind(at).await
                {
                    let host = Podman::open(places, places.last_valid_settings())?;
                    let names = [at.to_string(), format!("{}:{}", door.host, at.port())];
                    let seats = seats.entry(door.name.clone());
                    let seats = seats.or_insert_with(|| Arc::new(Semaphore::new(MAX_GUESTS)));
                    let way = Way::new(door.clone(), names, host, seats.clone());
                    let task = tokio::spawn(welcome(listener, at, way, strangers.clone()));
                    open.insert(at, (door, task));
                }
            }
        }
        sleep(EVERY).await;
    }
}

/// Whether Podman has moved to another user namespace, as `podman system migrate` makes it do. The
/// networks of new boxes are out of reach then, until systemd starts this service again.
fn is_left_behind() -> bool {
    let Some(folder) = env::var_os("XDG_RUNTIME_DIR") else { return false };
    let id = fs::read_to_string(PathBuf::from(folder).join("libpod/tmp/pause.pid"));
    let namespace = |process: &str| fs::read_link(format!("/proc/{process}/ns/user"));
    match id.map(|it| namespace(it.trim())) {
        Ok(Ok(podmans)) => namespace("self").is_ok_and(|own| own != podmans),
        // Nobody may look from one into the other.
        Ok(Err(error)) => error.kind() == ErrorKind::PermissionDenied,
        Err(_) => false,
    }
}

/// After an update the old program keeps running, and the kernel marks its file as deleted.
fn is_replaced() -> bool {
    let program = fs::read_link("/proc/self/exe");
    program.is_ok_and(|it| it.to_string_lossy().ends_with(" (deleted)"))
}

/// Empty while links are off. A mistake in the settings changes nothing.
fn doors(places: &Places) -> anyhow::Result<HashMap<SocketAddr, Door>> {
    let settings = places.last_valid_settings();
    let Some(host) = settings.links.host.clone() else { return Ok(HashMap::new()) };
    let addresses = addresses(&host)?;
    let mut doors = HashMap::new();
    for (name, links) in Podman::open(places, settings)?.all_links()? {
        for page in Page::ALL {
            for address in &addresses {
                let at = SocketAddr::new(*address, links.ports.of(page));
                doors.insert(
                    at,
                    Door { host: host.clone(), name: name.clone(), links: links.clone(), page },
                );
            }
        }
    }
    Ok(doors)
}

/// Where the name leads, except to localhost or to every network at once. `doctor` shows these to
/// the owner, because a short name can also lead to the home network.
pub fn addresses(host: &LinkHost) -> anyhow::Result<Vec<IpAddr>> {
    let found = (host.to_string(), 0).to_socket_addrs();
    let found = found.with_context(|| format!("{host} leads nowhere"))?;
    let mut addresses: Vec<_> = found.map(|it| it.ip().to_canonical()).collect();
    addresses.retain(|it| {
        let is_link_local = matches!(it, IpAddr::V6(it) if it.is_unicast_link_local());
        !it.is_loopback() && !it.is_unspecified() && !it.is_multicast() && !is_link_local
    });
    addresses.sort();
    addresses.dedup();
    ensure!(!addresses.is_empty(), "{host} leads only to localhost");
    Ok(addresses)
}

/// Dropping `open` ends every connection, so an old key is worth nothing once a box is removed or
/// links are off.
async fn welcome(listener: TcpListener, at: SocketAddr, way: Way, strangers: Arc<Strangers>) {
    let (open, closed) = watch::channel(());
    let way = Arc::new(way);
    loop {
        let Ok((socket, from)) = listener.accept().await else {
            // Too many open files, for example.
            sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Ok(line) = prepare(&socket).and_then(|()| Ok(socket.as_fd().try_clone_to_owned()?))
        else {
            continue;
        };
        let (way, closed) = (way.clone(), closed.clone());
        let visitor = Arc::new(Visitor { way, guest: OnceLock::new(), closed, line });
        let task = visitor.spawn(attend(socket, visitor.clone()));
        let visitor = Arc::downgrade(&visitor);
        strangers.add(Stranger { at, from: from.ip().to_canonical(), visitor, task });
        // Everyone gets a chance to show the key before many others can push them out.
        yield_now().await;
        let _still_open = &open;
    }
}

/// All connections that showed no key yet, the oldest first.
#[derive(Default)]
struct Strangers(std::sync::Mutex<VecDeque<Stranger>>);

struct Stranger {
    at: SocketAddr,
    from: IpAddr,
    visitor: Weak<Visitor>,
    task: AbortHandle,
}

impl Strangers {
    fn add(&self, new: Stranger) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|it| it.visitor.upgrade().is_some_and(|it| it.guest.get().is_none()));
        let known: Vec<_> = all.iter().map(|it| (it.at, it.from)).collect();
        if let Some(gone) = whom_to_send_away(&known, new.at).and_then(|it| all.remove(it)) {
            gone.task.abort();
        }
        all.push_back(new);
    }
}

/// None while there is room. The oldest one of whoever has the most, so that a flood pushes out
/// itself and not the owner on another device. Boxes come from an address of this machine.
fn whom_to_send_away(all: &[(SocketAddr, IpAddr)], door: SocketAddr) -> Option<usize> {
    let is_here = |it: &&(SocketAddr, IpAddr)| it.0 == door;
    let is_door_full = all.iter().filter(is_here).count() >= MAX_STRANGERS;
    if !is_door_full && all.len() < MAX_ALL_STRANGERS {
        return None;
    }
    let counts = |it: &&(SocketAddr, IpAddr)| !is_door_full || is_here(it);
    let mut most: HashMap<IpAddr, usize> = HashMap::new();
    all.iter().filter(counts).for_each(|(_, from)| *most.entry(*from).or_default() += 1);
    let (worst, _) = most.into_iter().max_by_key(|(_, count)| *count)?;
    all.iter().position(|it| counts(&it) && it.1 == worst)
}

/// Who is behind one connection of a browser.
struct Visitor {
    way: Arc<Way>,
    /// Set once the key was shown. A WebSocket keeps it for as long as it lasts.
    guest: OnceLock<OwnedSemaphorePermit>,
    /// Fails once the door is closed.
    closed: watch::Receiver<()>,
    line: OwnedFd,
}

/// Otherwise the kernel keeps what a visitor never took for minutes, and counts it as memory of
/// this service.
impl Drop for Visitor {
    fn drop(&mut self) {
        let _ = sockopt::set_tcp_user_timeout(&self.line, 5000);
    }
}

impl Visitor {
    /// The work ends when the door closes.
    fn spawn(&self, work: impl Future<Output = ()> + Send + 'static) -> AbortHandle {
        let mut closed = self.closed.clone();
        let work = async move {
            tokio::select! {
                () = work => {}
                _ = closed.changed() => {}
            }
        };
        tokio::spawn(work).abort_handle()
    }

    fn is_welcome(&self) -> bool {
        if self.guest.get().is_none()
            && let Ok(seat) = self.way.seats.clone().try_acquire_owned()
        {
            let _ = self.guest.set(seat);
        }
        self.guest.get().is_some()
    }
}

async fn attend(socket: TcpStream, visitor: Arc<Visitor>) {
    let guest = visitor.clone();
    let answer = service_fn(move |request| {
        let visitor = guest.clone();
        async move { Ok::<_, Infallible>(answer(&visitor, request).await) }
    });
    let served = server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(10))
        .max_buf_size(MAX_HEADERS)
        // Broadway only understands names of headers as browsers write them.
        .preserve_header_case(true)
        .serve_connection(TokioIo::new(socket), answer)
        .with_upgrades()
        .await;
    // The browser went away in the middle, so nobody waits for the rest.
    if served.is_err() {
        let _ = sockopt::set_socket_linger(&visitor.line, Some(Duration::ZERO));
    }
}

async fn answer(visitor: &Arc<Visitor>, request: Request<Incoming>) -> Response<Body> {
    let Door { name, links, .. } = &visitor.way.door;
    let names = &visitor.way.names;
    match gate::judge(names, name, &links.key, request.method(), request.uri(), request.headers()) {
        Verdict::Remember { cookie, then } => go_on(&cookie, &then),
        Verdict::Refuse(Reason::NoKey) => {
            let mut refusal = message(StatusCode::FORBIDDEN, "Open the link from the chat again.");
            // Makes room for others.
            refusal.headers_mut().insert(CONNECTION, HeaderValue::from_static("close"));
            refusal
        }
        Verdict::Refuse(Reason::OtherPage) => message(
            StatusCode::FORBIDDEN,
            "Open the link from the chat again. This address only works from its start page.",
        ),
        Verdict::Enter if !visitor.is_welcome() => {
            message(StatusCode::SERVICE_UNAVAILABLE, "Too many connections are open.")
        }
        Verdict::Enter => match visitor.way.clone().connect().await {
            Ok(socket) => pass_on(visitor, socket, request).await.unwrap_or_else(|_| {
                message(StatusCode::BAD_GATEWAY, "The page in the box gave no proper answer.")
            }),
            Err(_) => message(
                StatusCode::BAD_GATEWAY,
                "Nothing is running here. Ask the agent to start it, then reload.",
            ),
        },
    }
}

/// Leads through a door into the box behind it.
struct Way {
    door: Door,
    /// What a browser may call it.
    names: [String; 2],
    host: Podman,
    /// Held during a connection attempt, so a box that does not answer occupies one thread.
    network: Arc<Mutex<Network>>,
    seats: Arc<Semaphore>,
}

/// Asking Podman takes a process, and a page may consist of hundreds of files.
#[derive(Default)]
struct Network {
    /// Out of date once the box restarts.
    known: Option<File>,
    looked_up: Option<Instant>,
}

impl Way {
    fn new(door: Door, names: [String; 2], host: Podman, seats: Arc<Semaphore>) -> Self {
        Self { door, names, host, network: Arc::default(), seats }
    }

    async fn connect(self: Arc<Self>) -> anyhow::Result<TcpStream> {
        // The work keeps it, even if the browser goes away meanwhile.
        let mut network = self.network.clone().lock_owned().await;
        let socket = spawn_blocking(move || self.connect_in_box(&mut network)).await??;
        // Without blocking, or a silent box would stop the whole service.
        socket.set_nonblocking(true)?;
        prepare(&socket)?;
        // At the end, whatever the box never took is thrown away.
        sockopt::set_socket_linger(&socket, Some(Duration::ZERO))?;
        Ok(TcpStream::from_std(socket)?)
    }

    fn connect_in_box(&self, network: &mut Network) -> anyhow::Result<std::net::TcpStream> {
        let Door { name, links, page, .. } = &self.door;
        let port = page.port_in_box();
        let socket = match network.known.as_ref().map(|it| connect(it, port)) {
            Some(Ok(socket)) => socket,
            _ => {
                let is_recent = |at: Instant| at.elapsed() < Duration::from_secs(1);
                ensure!(!network.looked_up.is_some_and(is_recent), "nothing answered just now");
                ensure!(self.host.links(name)?.as_ref() == Some(links), "this box is gone");
                let path = self.host.network(name);
                network.looked_up = Some(Instant::now());
                connect(network.known.insert(File::open(path?)?), port)?
            }
        };
        // Names are used again, but keys are not. So this is still the box that the key is for, and
        // it was not replaced in between.
        ensure!(self.host.links(name)?.as_ref() == Some(links), "this box is gone");
        Ok(socket)
    }
}

/// Entering a network changes the whole thread, so this one does nothing else and ends. The socket
/// keeps the network of the box.
fn connect(network: &File, port: u16) -> anyhow::Result<std::net::TcpStream> {
    let work = || {
        move_into_link_name_space(network.as_fd(), Some(LinkNameSpaceType::Network))
            .context("could not enter the network of the box")?;
        let address = SocketAddr::from(([127, 0, 0, 1], port));
        Ok(std::net::TcpStream::connect_timeout(&address, Duration::from_secs(5))?)
    };
    thread::scope(|scope| {
        let thread = thread::Builder::new().spawn_scoped(scope, work)?;
        thread.join().unwrap_or_else(|_| bail!("the connection attempt failed"))
    })
}

/// The kernel would let the buffers grow to megabytes, and hold back small messages.
fn prepare(socket: &impl AsFd) -> anyhow::Result<()> {
    sockopt::set_tcp_nodelay(socket, true)?;
    sockopt::set_socket_send_buffer_size(socket, SOCKET_BUFFER)?;
    Ok(sockopt::set_socket_recv_buffer_size(socket, SOCKET_BUFFER)?)
}

/// Streams both ways without an end, as difit's live updates and Broadway's WebSocket need.
async fn pass_on(
    visitor: &Arc<Visitor>,
    socket: TcpStream,
    mut request: Request<Incoming>,
) -> anyhow::Result<Response<Body>> {
    let port = visitor.way.door.page.port_in_box();
    let browser = gate::asks_for_websocket(request.headers()).then(|| upgrade::on(&mut request));
    gate::for_box(request.headers_mut(), port);
    *request.version_mut() = Version::HTTP_11;
    // Only the path: a browser could be made to send a whole address.
    let path = request.uri().path_and_query().map_or("/", |it| it.as_str());
    *request.uri_mut() = path.parse()?;
    let to_box = socket.as_fd().try_clone_to_owned()?;
    // Some servers send a few of these before the answer. The library reads them without a break, so
    // endless ones would hold up everyone.
    let (line, count) = (socket.as_fd().try_clone_to_owned()?, AtomicUsize::new(0));
    on_informational(&mut request, move |_| {
        if count.fetch_add(1, Ordering::Relaxed) == 10 {
            let _ = shutdown(&line, Shutdown::Both);
        }
    });

    let (mut sender, connection) = client::conn::http1::Builder::new()
        .preserve_header_case(true)
        .title_case_headers(true)
        .max_buf_size(64 * 1024)
        .handshake(TokioIo::new(socket))
        .await?;
    // Ends with the answer, although the box may keep its side open.
    let line = AbortOnDrop(visitor.spawn(async move {
        let _ = connection.with_upgrades().await;
    }));
    let mut response = sender.send_request(request).await?;
    *response.version_mut() = Version::HTTP_11;
    let is_websocket = response.status() == StatusCode::SWITCHING_PROTOCOLS;
    let answer = upgrade::on(&mut response);
    gate::for_browser(response.headers_mut(), port);
    if is_websocket {
        let browser = browser.context("the box changed the protocol without being asked")?;
        let headers = response.headers_mut();
        headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
        headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
        // Ends in order, unlike a request that was answered. Simple servers do not expect a reset.
        sockopt::set_socket_linger(&to_box, None)?;
        sockopt::set_tcp_user_timeout(&to_box, 5000)?;
        // Keeps its seat.
        let guest = visitor.clone();
        visitor.spawn(async move {
            let _ = relay(browser, answer).await;
            drop((guest, line));
        });
        return Ok(response.map(|it| it.boxed()));
    }
    let hold = move |frame| {
        let _ = &line;
        frame
    };
    Ok(response.map(|it| it.map_frame(hold).boxed()))
}

struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn relay(browser: OnUpgrade, page: OnUpgrade) -> anyhow::Result<()> {
    let (browser, page) = (browser.await?, page.await?);
    tokio::io::copy_bidirectional(&mut TokioIo::new(browser), &mut TokioIo::new(page)).await?;
    Ok(())
}

/// A page instead of a redirect. After a redirect, browsers still count the request as one of the
/// website that holds the link, and keep a strict cookie back.
fn go_on(cookie: &str, then: &str) -> Response<Body> {
    let mut response = message(StatusCode::OK, "One moment…");
    let headers = [
        ("set-cookie", cookie),
        ("refresh", &format!("0;url={then}")),
        // The next request has to say where it comes from, but without the key. See `gate::judge`.
        ("referrer-policy", "origin"),
    ];
    for (name, value) in headers {
        match value.parse() {
            Ok(value) => response.headers_mut().insert(name, value),
            Err(_) => return message(StatusCode::BAD_REQUEST, "This address is not valid."),
        };
    }
    response
}

/// Marked, so that `doctor` can tell who answers at a port.
pub const SERVER: &str = "agentbako";

fn message(status: StatusCode, text: &'static str) -> Response<Body> {
    let page = format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\">\
         <title>agentbako</title><style>body{{font:1.1em sans-serif;margin:3em;\
         color-scheme:light dark}}</style><p>{text}"
    );
    let mut response =
        Response::new(Full::from(page).map_err(|never: Infallible| match never {}).boxed());
    *response.status_mut() = status;
    let headers = [
        ("server", SERVER),
        ("content-type", "text/html; charset=utf-8"),
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-frame-options", "DENY"),
        ("cross-origin-resource-policy", "same-origin"),
        ("content-security-policy", "default-src 'none'; style-src 'unsafe-inline'"),
    ];
    for (name, value) in headers {
        response.headers_mut().insert(name, HeaderValue::from_static(value));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flood_pushes_out_itself_and_not_the_owner_on_another_device() {
        let door = |port| SocketAddr::from(([100, 64, 1, 1], port));
        let machine = IpAddr::from([100, 64, 1, 1]);
        let laptop = IpAddr::from([100, 64, 1, 2]);

        // At one door, where the owner came first.
        let mut all = vec![(door(28100), laptop)];
        all.extend([(door(28100), machine); MAX_STRANGERS - 2]);
        assert_eq!(whom_to_send_away(&all, door(28100)), None);
        all.push((door(28100), machine));
        assert_eq!(whom_to_send_away(&all, door(28100)), Some(1));
        assert_eq!(whom_to_send_away(&all, door(28102)), None);

        // At all doors, none of which is full.
        let mut all = vec![(door(28100), laptop)];
        let ports = (0..).map(|it| 28100 + it % 20).take(MAX_ALL_STRANGERS - 1);
        all.extend(ports.map(|port| (door(port), machine)));
        assert_eq!(whom_to_send_away(&all, door(28150)), Some(1));
    }
}
