# Async and concurrency

## Async cores

An async core uses the async forms of the capability traits:
`AsyncInspect` and `AsyncPerform`, with `inspect_async` and
`perform_async`. Every sync capability is also an async one, so the same
core runs on Tokio or smol, and on `Std` or `Sim` through
[`block_on`](crate::future::block_on):

```rust
# #[cfg(all(feature = "test", feature = "time"))] {
use core::time::Duration;
use seam::prelude::*;
use seam::ops::time::{Now, Sleep};

async fn pause<C: AsyncPerform<Sleep> + Inspect<Now>>(c: &mut C) -> Duration {
    let start = c.inspect(Now);
    c.perform_async(Sleep(Duration::from_secs(2))).await;
    c.inspect(Now) - start
}

let mut sim = seam::test::Sim::new();
assert_eq!(seam::future::block_on(pause(&mut sim)), Duration::from_secs(2));
# }
```

On a sync capability every future is ready on its first poll, so
`block_on` never waits.

## `Send` cores, for multithreaded runtimes

Rust cannot be generic over whether a future is `Send`. A core whose
future must be (one spawned on Tokio's multithreaded runtime) uses the
`Send` forms: `SendInspect` and `SendPerform`, with `inspect_send` and
`perform_send`, and `SendProvide` / `SendLend` with `acquire_send` /
`lend_send` for scopes. Helpers come in the same three forms:
`write_all`, `write_all_async`, `write_all_send`.

```rust
# #[cfg(all(feature = "test", feature = "time"))] {
use core::time::Duration;
use seam::prelude::*;
use seam::ops::time::Sleep;

async fn heartbeat<C: SendPerform<Sleep> + Send>(c: &mut C, beats: u32) {
    for _ in 0..beats {
        c.perform_send(Sleep(Duration::from_secs(1))).await;
    }
}

// `Sim` is `Send + Sync`, so a `Send` core runs on it too.
let mut sim = seam::test::Sim::new();
seam::future::block_on(heartbeat(&mut sim, 3));
# }
```

In `main`, run it on Tokio's multithreaded runtime with
`seam::tokio::block_on_multi_thread` (feature `rt-multi-thread`);
`seam::tokio::block_on` builds a current-thread one:

```rust,no_run
# #[cfg(all(feature = "tokio", feature = "rt-multi-thread", feature = "time"))] {
# use core::time::Duration;
# use seam::prelude::*;
# use seam::ops::time::Sleep;
# async fn heartbeat<C: SendPerform<Sleep> + Send>(c: &mut C, beats: u32) {
#     for _ in 0..beats {
#         c.perform_send(Sleep(Duration::from_secs(1))).await;
#     }
# }
seam::tokio::block_on_multi_thread(heartbeat(&mut seam::tokio::Tokio, 3));
# }
```

Tokio covers what waits (time, files, the network, stdio, processes,
signals, tasks, channels) but has no environment or randomness; a Tokio
program takes those from `Std` in the same [root](crate::_docs::guide::roots).
smol (`seam::smol::Smol`, run with `seam::smol::block_on`) covers the
same, with Ctrl-C for signals, and pairs with `Std` the same way.
futures-rs (`seam::futures`) adds what needs no runtime at all: channels
and locks, tasks on any futures-rs executor, and `within` to race a
future against a handler's clock.

The wrapper crates' async handlers (`Reqwest`, `Sqlx`, `Notify`, `Ash`)
work under any of them; see the [README](https://github.com/parzivale/seam#handlers)
for what each needs.

A sync operation raised to async still blocks: a `Std` file read inside an
async core blocks the runtime's thread. That is sometimes what a program
wants (a small CLI, a test, an instant operation like `Now`) and is
documented rather than prevented.

## Tasks

Spawning is an acquisition. The scope gets a handle to the task, and
waits for it if it succeeds or aborts it if not. Tasks are `'static`, so
each takes its own clone of the capability (`Std`, `Tokio`, `Smol` and
roots of them are `Copy`; the simulated capabilities are `Clone`).

A server spawns a task per connection with `SpawnWith`: the listener
accepts the connection straight into a new task, whose body is a
`TaskBody`, and the handle's scope detaches it so the loop can accept the
next one. Here it runs on the simulated runtime (below):

```rust
# #[cfg(all(feature = "test", feature = "rt", feature = "net", feature = "time"))] {
use core::time::Duration;
use std::net::SocketAddr;
use seam::io;
use seam::prelude::*;
use seam::ops::io::{Write, read_to_end_send, write_all_send};
use seam::ops::net::{Accept, TcpBind, TcpConnect};
use seam::ops::task::{Detach, Spawn, SpawnWith, TaskBody};
use seam::ops::time::Sleep;
use seam::test::Sim;
use seam::test::rt::net::{TcpListener, TcpStream};
use seam::test::rt::{JoinHandle, Runtime};

/// Greets one connection. The stream is shut down cleanly if it succeeds.
struct Greet;

impl<S: for<'a> SendPerform<Write<'a>> + Send> TaskBody<S> for Greet {
    type Output = ();
    type Error = io::Error;

    async fn run(self, stream: &mut S) -> io::Result<()> {
        write_all_send(stream, b"hello\n").await
    }
}

/// Accepts forever, a task per connection.
async fn serve<C, L, S, H>(c: &mut C, addr: SocketAddr) -> io::Result<()>
where
    C: SendProvide<TcpBind<L>> + Send,
    L: SendProvide<SpawnWith<Accept<S>, Greet, H>> + Send,
    H: SendPerform<Detach> + Send,
{
    c.acquire_send(TcpBind::new(addr), async |_, listener| loop {
        let task = SpawnWith::new(Accept::new(), Greet);
        listener
            .acquire_send(task, async |_, task| {
                task.perform_send(Detach).await;
                io::Result::Ok(())
            })
            .await?;
    })
    .await
}

let addr = SocketAddr::from(([127, 0, 0, 1], 80));
Runtime::new(Sim::new()).block_on(|mut sim| async move {
    let mut other = sim.clone();
    let serving = Spawn::<_, JoinHandle<io::Result<()>>>::new(async move {
        serve::<_, TcpListener, TcpStream, JoinHandle<io::Result<()>>>(&mut other, addr).await
    });
    sim.acquire_send(serving, async |sim, server| {
        // A spawned task first runs when this one waits. Until the server
        // has bound, a connect fails at once with `ConnectionRefused`, so
        // wait for it.
        sim.perform_send(Sleep(Duration::from_millis(1))).await;
        let reply = sim
            .acquire_send(TcpConnect::<TcpStream>::new(addr), async |_, s| {
                let mut reply = Vec::new();
                read_to_end_send(s, &mut reply).await?;
                io::Result::Ok(reply)
            })
            .await?;
        assert_eq!(reply, b"hello\n");
        // The server never returns: detach it rather than wait for it.
        server.perform_send(Detach).await;
        io::Result::Ok(())
    })
    .await
    .unwrap();
});
# }
```

Nobody joins a detached task, so its result is dropped with it: an `Err`
its body returns is not reported anywhere. Log it in the body if it
matters. The result also decides how the stream closes: on `Ok` it is shut
down cleanly, so the peer sees end of input, and on `Err` it is just
closed. A body that treats an expected end, such as a read timing out, as
a normal close should return `Ok`.

[`examples/echo_server.rs`](https://github.com/parzivale/seam/blob/main/crates/seam/examples/echo_server.rs)
is the complete server, on Tokio, with a task per connection, and tested
on the simulated runtime across seeds.

## Testing concurrent async cores

`seam::test::rt::Runtime` runs async code over a `Sim` on a deterministic,
single-threaded executor. Cores get a `seam::test::rt::AsyncSim`, a clonable capability
over the same world:

```rust
# #[cfg(all(feature = "test", feature = "rt", feature = "time"))] {
use core::time::Duration;
use seam::prelude::*;
use seam::ops::task::{Join, Spawn};
use seam::ops::time::{Now, Sleep};
use seam::test::Sim;
use seam::test::rt::{JoinHandle, Runtime};

let rt = Runtime::new(Sim::new());
rt.block_on(|mut sim| async move {
    let mut other = sim.clone();
    let slow = async move { other.perform_send(Sleep(Duration::from_secs(60))).await };
    sim.acquire_async(Spawn::<_, JoinHandle<()>>::new(slow), async |sim, task| {
        sim.perform_send(Sleep(Duration::from_secs(1))).await;
        task.perform_send(Join::new()).await
    })
    .await
    .unwrap();
    // A minute of timers takes no real time: the clock jumps when every
    // task is waiting.
    assert_eq!(sim.inspect(Now).since_epoch(), Duration::from_secs(60));
});
# }
```

- **Waiting.** Reads, accepts, receives and `CtrlC` suspend until another
  task makes them possible. The runtime's own sockets are in
  `seam::test::rt::net`: name those types (`TcpListener`, `TcpStream`,
  `UdpSocket`) on the runtime, since the plain `Sim`'s in
  `seam::test::net` never wait.
- **Tasks.** A task that panics joins as `JoinError::Panicked`, and one
  aborted or dropped before it finishes as `JoinError::Cancelled`. Tasks
  still running when `block_on` returns are dropped, so detach a server
  that runs forever instead of waiting for it.
- **Virtual time.** `Sleep` registers a timer. When no task is ready, the
  clock jumps to the earliest deadline.
- **Seeded scheduling.** `Runtime::with_seed(sim, seed)` picks the next
  ready task from a seed. The same seed gives the same interleaving; loop
  over seeds to explore others, and replay a failure from its seed. This
  seed only orders tasks: random numbers come from the `Sim`'s own seed
  (`Sim::with_seed`, or a world file's `seed`), which it never changes.
- **Deadlocks.** With no task ready and no timer set, `block_on` panics
  with a message naming the schedule seed, and `try_block_on` returns
  `Deadlock`, instead of hanging. An assertion does not know the seed, so
  put it in the message: `assert_eq!(got, want, "seed {seed}")`. See
  [replaying a failure](crate::_docs::guide::testing#seeds-and-replaying-a-failure).
- **Between runs.** `rt.with_sim(|sim| ..)` sets the world up before a run
  and inspects it after.
- **During a run.** `AsyncSim::with_sim(|sim| ..)` reaches the world from
  inside a run, and `AsyncSim::raise_ctrl_c()` delivers a Ctrl-C and wakes
  a task waiting for one. Raising it through `with_sim` on the plain `Sim`
  does not wake that task.

## Threads

On `seam-std`, `Spawn`, `SpawnSet` and `SpawnWith` run closures on OS
threads, with the same scope rules, except that a thread cannot be aborted:
a scope that fails joins it. Channels and cells (`Channel`, `SendMsg`,
`RecvMsg`, `Share`, `Load`, `Update`) come from the handler like every
other effect, so threads share state only through operations.

`seam::test::threads::Threads` tests such cores: each simulated thread is a
real thread, but only one runs at a time, and every operation is a
scheduling point where the seed picks which runnable thread continues.

```rust
# #[cfg(all(feature = "test", feature = "rt", feature = "sync"))] {
use seam::prelude::*;
use seam::ops::sync::{Channel, RecvMsg, SendMsg};
use seam::ops::task::{Join, JoinError, Spawn};
use seam::test::Sim;
use seam::test::threads::sync::{Receiver, Sender};
use seam::test::threads::{JoinHandle, Threads};

for seed in 0..8 {
    let threads = Threads::with_seed(Sim::new(), seed);
    let got = threads.run(|mut sim| {
        let (mut tx, mut rx): (Sender<u32>, Receiver<u32>) = sim.perform(Channel::unbounded());
        let worker = Spawn::<_, JoinHandle<()>>::new(move || {
            tx.perform(SendMsg(7)).unwrap();
        });
        sim.acquire(worker, |_, thread| {
            let v = rx.perform(RecvMsg::new()).unwrap();
            thread.perform(Join::new())?;
            Ok::<_, JoinError>(v)
        })
        .unwrap()
    });
    assert_eq!(got, 7);
}
# }
```

Blocking operations (receives, sends to a full channel, joins, reads,
accepts, `CtrlC`) block the simulated thread until another makes them
possible, `Sleep` uses the same jumping virtual clock, and a deadlock is
reported, naming the schedule seed to replay it with. As on the runtime,
the seed only orders threads; random numbers come from the `Sim`'s seed.
An `Update` holds its cell for the whole closure, as a mutex would.

### Sharing a receiver

Senders clone; a receiver does not. It is single-consumer, on every
handler. To share one between workers, put it in a `Share` cell and
receive inside `Update`: the cell lets one worker at a time hold the
receiver, and a worker blocked receiving holds it until a message arrives
(or every sender is gone, which then ends each worker's loop in turn).

A generic sync core cannot name the type of a closure it would spawn,
and `Spawn<F, H>` in its bound needs one. Take the closure from a factory
argument instead: `F` stays a type parameter, and the caller's closure
fixes it.

```rust
# #[cfg(all(feature = "test", feature = "rt", feature = "sync"))] {
use seam::prelude::*;
use seam::ops::sync::{Channel, RecvMsg, SendMsg, Share, Update};
use seam::ops::task::{Join, JoinError, Spawn};
use seam::test::Sim;
use seam::test::threads::sync::{Receiver, Sender, Shared};
use seam::test::threads::{JoinHandle, Threads};

/// Runs two workers, each built by `worker`, and adds up their results.
fn sum_with_two<C, F, H>(c: &mut C, worker: impl Fn() -> F) -> Result<u64, JoinError>
where
    C: Provide<Spawn<F, H>>,
    H: Perform<Join<u64>>,
{
    c.acquire(Spawn::new(worker()), |c, a| {
        c.acquire(Spawn::new(worker()), |_, b| {
            Ok(a.perform(Join::new())? + b.perform(Join::new())?)
        })
    })
}

for seed in 0..8 {
    let total = Threads::with_seed(Sim::new(), seed).run(|mut sim| {
        let (mut tx, rx): (Sender<u64>, Receiver<u64>) = sim.perform(Channel::unbounded());
        let jobs: Shared<Receiver<u64>> = sim.perform(Share::new(rx));
        for n in 1..=10 {
            tx.perform(SendMsg(n)).unwrap();
        }
        drop(tx);
        sum_with_two::<_, _, JoinHandle<u64>>(&mut sim, || {
            let mut jobs = jobs.clone();
            move || {
                let mut recv = |rx: &mut Receiver<u64>| rx.perform(RecvMsg::new());
                let mut sum = 0;
                while let Ok(n) = jobs.perform(Update::new(&mut recv)) {
                    sum += n;
                }
                sum
            }
        })
        .unwrap()
    });
    assert_eq!(total, 55, "seed {seed}");
}
# }
```

On `Std` the same core spawns OS threads, with
`seam::stdlib::task::JoinHandle<u64>` for `H`.

### `seam::io::Error` is not `std::io::Error`

seam's operations report `seam::io::Error` (`seam::io::Result`), a type of
its own that works without std. A task or thread whose body returns
`std::io::Result` does not mix with one returning `seam::io::Result`: give
them one error type. With std, both directions convert with `From`, so `?`
does it: `?` on a `std::io::Result` in a function returning
`seam::io::Result` keeps the original error as the source, and `?` on a
seam result in a function returning `std::io::Result` converts the other
way.

## Timeouts

Any operation that waits can be given a deadline with `Timeout`. Its
outcome is the operation's own, so a receive that times out reports
`Empty`, a send `Full` with the value handed back, I/O
`io::ErrorKind::TimedOut`, and a join `JoinError::TimedOut` with the task
still running. An operation that times out had no effect: nothing was
read, received or sent.

`Timeout` is in `seam::ops::time` (feature `time`), and a core names it in
its bound, as `S: for<'a> SendPerform<Timeout<Read<'a>>>`:

```rust
# #[cfg(all(feature = "test", feature = "rt", feature = "net", feature = "time"))] {
use core::time::Duration;
use std::net::SocketAddr;
use seam::io;
use seam::prelude::*;
use seam::ops::io::Read;
use seam::ops::net::{TcpBind, TcpConnect};
use seam::ops::time::{Now, Timeout};
use seam::test::Sim;
use seam::test::rt::Runtime;
use seam::test::rt::net::{TcpListener, TcpStream};

/// Reads what arrives within `limit`, or `None` if nothing does.
async fn read_within<S>(s: &mut S, buf: &mut [u8], limit: Duration) -> io::Result<Option<usize>>
where
    S: for<'a> SendPerform<Timeout<Read<'a>>> + Send,
{
    match s.perform_send(Timeout::new(limit, Read(buf))).await {
        Ok(n) => Ok(Some(n)),
        Err(e) if e.kind() == io::ErrorKind::TimedOut => Ok(None),
        Err(e) => Err(e),
    }
}

let addr = SocketAddr::from(([127, 0, 0, 1], 80));
Runtime::new(Sim::new()).block_on(|mut sim| async move {
    sim.acquire_send(TcpBind::<TcpListener>::new(addr), async |sim, _listener| {
        sim.acquire_send(TcpConnect::<TcpStream>::new(addr), async |sim, s| {
            // Nobody writes, so the read gives up after five virtual seconds.
            assert_eq!(read_within(s, &mut [0; 64], Duration::from_secs(5)).await?, None);
            assert_eq!(sim.inspect(Now).since_epoch(), Duration::from_secs(5));
            io::Result::Ok(())
        })
        .await
    })
    .await
    .unwrap();
});
# }
```

A `Timeout` wraps one operation, so helpers built from several, like
`read_exact`, `write_all` and the line readers (`BufReader::read_line`,
`read_line_async`, `read_line_send`), have no timed form. To bound the
whole, time each operation against a deadline of your own: read `Now`
once, and give each operation the time left. To read lines with a timeout
on each read, perform `Timeout<Read>` on the stream yourself and split
what arrives on `\n`.

A timeout of zero is a non-blocking attempt: `try_send` and `try_recv` are
built that way. On the simulated runtime and threads, timeouts run on the
virtual clock, so a test can check exactly when one fired; on the plain
`Sim`, one that cannot finish at once expires at once, without moving the
clock. On Tokio the deadline runs on Tokio's clock, so paused time
(`test-util`) applies.
