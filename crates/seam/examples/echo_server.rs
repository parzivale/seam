//! A TCP echo server on Tokio.
//!
//! ```text
//! cargo run -p seam-rs --example echo_server --features tokio,std,rt,rt-multi-thread,net,env,io-std,test,time -- 127.0.0.1:7878
//! ```
//!
//! The server spawns a task per connection, through `SpawnWith`,
//! on Tokio's multithreaded runtime, and detaches it. Each connection's
//! stream is used inside a scope, so it is shut down cleanly when the echo
//! succeeds. The per-connection logic is an async
//! core with `Send` bounds. The tests run it against the in-memory network
//! in `seam::test`, with no sockets: the connection handler on the plain
//! `Sim`, with no runtime, and the whole server, accept loop and tasks
//! included, on the deterministic runtime across seeds.
//!
//! `main` builds a root of two handlers: Tokio for the network and stdio,
//! and std for the command-line arguments, which have nothing to do with
//! Tokio.

use seam::io;
use seam::ops::io::{Write, write_all_send};
use seam::ops::stdio::{OpenStdout, print_send};
use std::marker::PhantomData;
use std::net::SocketAddr;

use seam::ops::env::Args;
use seam::ops::io::Read;
use seam::ops::net::{Accept, LocalAddr, PeerAddr, TcpBind};
use seam::ops::task::{Detach, SpawnWith, TaskBody};
use seam::prelude::*;

/// Echoes everything it reads until the peer closes its end. Returns the
/// number of bytes echoed.
async fn echo<S>(stream: &mut S) -> io::Result<u64>
where
    S: for<'a> SendPerform<Read<'a>> + for<'a> SendPerform<Write<'a>> + Send,
{
    let mut buf = [0; 1024];
    let mut total = 0;
    loop {
        let n = stream.perform_send(Read(&mut buf)).await?;
        if n == 0 {
            return Ok(total);
        }
        write_all_send(stream, &buf[..n]).await?;
        total += n as u64;
    }
}

/// One connection: echo it, then log how it went. Runs inside the
/// connection's scope, so the stream is shut down cleanly if this returns
/// `Ok`, and just closed if it returns `Err` or the task is aborted.
async fn connection<C, O, S>(log: &mut C, stream: &mut S) -> io::Result<()>
where
    C: SendProvide<OpenStdout<O>> + Send,
    O: for<'a> SendPerform<Write<'a>> + Send,
    S: for<'a> SendPerform<Read<'a>> + for<'a> SendPerform<Write<'a>> + Inspect<PeerAddr> + Send,
{
    let peer = stream.inspect(PeerAddr)?;
    let result = echo(stream).await;
    let line = match &result {
        Ok(n) => format!("{peer}: echoed {n} bytes\n"),
        Err(e) => format!("{peer}: {e}\n"),
    };
    print_send(log, line.as_bytes()).await?;
    result.map(drop)
}

/// The task that handles one connection: owns a clone of the capability,
/// for logging, and borrows the stream the listener accepted for it. A named
/// type, so that `serve`'s bounds can name it, and nothing is boxed. `O` is
/// the handler's standard output type, which the task logs to.
struct Echo<C, O>(C, PhantomData<fn() -> O>);

impl<C, O, S> TaskBody<S> for Echo<C, O>
where
    C: SendProvide<OpenStdout<O>> + Send + 'static,
    O: for<'a> SendPerform<Write<'a>> + Send + 'static,
    S: for<'a> SendPerform<Read<'a>> + for<'a> SendPerform<Write<'a>> + Inspect<PeerAddr> + Send,
{
    type Output = ();
    type Error = io::Error;

    async fn run(mut self, stream: &mut S) -> io::Result<()> {
        connection(&mut self.0, stream).await
    }
}

/// Binds `addr` and serves forever, each connection in its own task.
///
/// The listener exists only inside its scope, and a connection only inside
/// the task it is accepted into: `SpawnWith` has the listener accept the
/// connection and hand it to a new task running `Echo`, which owns it.
async fn serve<C, O, L, S, H>(c: &mut C, addr: SocketAddr) -> io::Result<()>
where
    C: SendProvide<TcpBind<L>> + SendProvide<OpenStdout<O>> + Clone + Send + 'static,
    O: for<'a> SendPerform<Write<'a>> + Send + 'static,
    L: SendProvide<SpawnWith<Accept<S>, Echo<C, O>, H>> + Inspect<LocalAddr> + Send,
    H: SendPerform<Detach> + Send,
{
    c.acquire_send(TcpBind::new(addr), async |c, listener| {
        let local = listener.inspect(LocalAddr)?;
        print_send(c, format!("listening on {local}\n").as_bytes()).await?;
        loop {
            let task = SpawnWith::new(Accept::new(), Echo(c.clone(), PhantomData));
            // The handle's scope would wait for the task; detach it so the
            // server can accept the next connection meanwhile.
            listener
                .acquire_send(task, async |_, task| {
                    task.perform_send(Detach).await;
                    io::Result::Ok(())
                })
                .await?;
        }
    })
    .await
}

/// Reads the address to listen on from the arguments.
fn listen_addr<C: Inspect<Args>>(c: &C) -> io::Result<SocketAddr> {
    match c.inspect(Args).get(1) {
        None => Ok(SocketAddr::from(([127, 0, 0, 1], 7878))),
        Some(arg) => arg.to_str().and_then(|a| a.parse().ok()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage: echo_server [addr:port]",
            )
        }),
    }
}

fn main() -> io::Result<()> {
    use seam::tokio::net::{TcpListener, TcpStream};
    use seam::tokio::task::JoinHandle;

    seam::tokio::block_on_multi_thread(async {
        use seam::effects as fx;
        use seam::stdlib::Std;
        use seam::tokio::Tokio;

        let mut root = seam::root![
            Std<fx::Args>,
            Tokio<fx::TcpBind, fx::OpenStdout>,
        ];
        let addr = listen_addr(&root)?;
        serve::<_, seam::tokio::stdio::Stdout, TcpListener, TcpStream, JoinHandle<io::Result<()>>>(
            &mut root, addr,
        )
        .await
    })
}

#[cfg(test)]
mod tests {
    use seam::ops::io::{read_to_end, read_to_end_send, write_all};
    use seam::ops::net::How;

    use seam::ops::net::{Shutdown, TcpConnect};
    use seam::test::Sim;
    use seam::test::net::{TcpListener, TcpStream};

    use super::*;

    /// The connection handler runs in the simulation, with no sockets and
    /// no runtime.
    #[test]
    fn echoes_until_the_client_closes() -> io::Result<()> {
        let mut sim = Sim::new();
        let addr = SocketAddr::from(([127, 0, 0, 1], 7));
        sim.acquire(TcpBind::<TcpListener>::new(addr), |sim, listener| {
            sim.acquire(TcpConnect::<TcpStream>::new(addr), |sim, client| {
                write_all(client, b"hello, ")?;
                write_all(client, b"seam")?;
                client.perform(Shutdown(How::Write))?;

                listener.acquire(Accept::<TcpStream>::new(), |_, server| {
                    block_on(connection(sim, server))
                })?;

                let mut reply = Vec::new();
                read_to_end(client, &mut reply)?;
                assert_eq!(reply, b"hello, seam");
                // The scope closed the server's end cleanly: end of input,
                // not an error.
                assert_eq!(client.perform(Read(&mut [0; 8]))?, 0);
                io::Result::Ok(())
            })
        })?;
        let log = String::from_utf8(sim.take_stdout()).unwrap();
        assert!(log.ends_with(": echoed 11 bytes\n"), "{log}");
        Ok(())
    }

    /// The whole server, accept loop and spawned tasks included, with three
    /// clients connecting at once, on the deterministic runtime. Each seed
    /// schedules the tasks differently; every one must echo correctly.
    #[test]
    fn serves_concurrent_clients_under_every_schedule() {
        use seam::ops::task::{Detach, JoinNext, Spawn, SpawnInto, SpawnSet};
        use seam::ops::time::Sleep;
        use seam::test::rt::net::{TcpListener as RtListener, TcpStream as RtStream};
        use seam::test::rt::{AsyncSim, JoinHandle, Runtime, TaskSet};

        let addr = SocketAddr::from(([127, 0, 0, 1], 7878));
        for seed in 0..16 {
            let rt = Runtime::with_seed(Sim::new(), seed);
            rt.block_on(|mut sim| async move {
                let mut server = sim.clone();
                let serving = Spawn::<_, JoinHandle<io::Result<()>>>::new(async move {
                    serve::<
                        AsyncSim,
                        seam::test::stdio::Stdout,
                        RtListener,
                        RtStream,
                        JoinHandle<io::Result<()>>,
                    >(&mut server, addr)
                    .await
                });
                sim.acquire_send(serving, async |sim, server| {
                    // Let the server bind before the clients connect.
                    sim.perform_send(Sleep(std::time::Duration::from_millis(1)))
                        .await;
                    let clients = SpawnSet::<TaskSet<io::Result<(String, Vec<u8>)>>>::new();
                    sim.acquire_send(clients, async |sim, clients| {
                        for name in ["alice", "bob", "carol"] {
                            let mut c = sim.clone();
                            let client = async move {
                                c.acquire_send(TcpConnect::<RtStream>::new(addr), async |_, s| {
                                    for part in [name, " says hi"] {
                                        write_all_send(s, part.as_bytes()).await?;
                                    }
                                    s.perform_send(Shutdown(How::Write)).await?;
                                    let mut reply = Vec::new();
                                    read_to_end_send(s, &mut reply).await?;
                                    io::Result::Ok((name.to_owned(), reply))
                                })
                                .await
                            };
                            let _ = clients.perform_send(SpawnInto::new(client)).await;
                        }
                        while let Some(result) = clients.perform_send(JoinNext::new()).await {
                            let (name, reply) = result.map_err(io::Error::from)??;
                            assert_eq!(
                                reply,
                                format!("{name} says hi").into_bytes(),
                                "seed {seed}"
                            );
                        }
                        io::Result::Ok(())
                    })
                    .await?;
                    // The server runs forever; let the runtime drop it.
                    server.perform_send(Detach).await;
                    io::Result::Ok(())
                })
                .await
                .unwrap();
            });
            let log = String::from_utf8(rt.with_sim(|s| s.take_stdout())).unwrap();
            assert!(
                log.starts_with("listening on 127.0.0.1:7878\n"),
                "seed {seed}: {log}"
            );
            assert_eq!(log.matches("echoed").count(), 3, "seed {seed}: {log}");
        }
    }

    #[test]
    fn address_comes_from_the_arguments() {
        let mut sim = Sim::new();
        assert_eq!(listen_addr(&sim).unwrap().port(), 7878);
        sim.set_args(["echo_server", "0.0.0.0:9000"]);
        assert_eq!(
            listen_addr(&sim).unwrap(),
            SocketAddr::from(([0, 0, 0, 0], 9000))
        );
        sim.set_args(["echo_server", "nope"]);
        assert!(listen_addr(&sim).is_err());
    }
}
