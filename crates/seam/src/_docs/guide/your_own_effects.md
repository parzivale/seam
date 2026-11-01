# Effects of your own

A program's own effects (bind mounts, a key-value store, a payment API, a
queue) are operations like seam's, with a real handler for production and
a simulated one for tests. This guide builds one end to end: bind mounts,
applied all or nothing.

## 1. The operations

Each operation is a type. [`Operation`](crate::Operation) names its
result; [`Effect`](crate::Effect) names its key, the marker a root routes
it by, which for an effect of your own is usually the type itself.
Read-only operations are also [`Query`](crate::Query)s, which lets them be
run through `Inspect`, from `&self`.

```rust
use std::path::PathBuf;
use seam::{Effect, Operation, io};

/// Bind `source` onto `target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindMount {
    pub source: PathBuf,
    pub target: PathBuf,
    pub read_only: bool,
}
impl Operation for BindMount {
    type Outcome = io::Result<()>;
}
impl Effect for BindMount {
    type Key = BindMount;
}

/// Unmount whatever is on `target`.
pub struct Unmount {
    pub target: PathBuf,
}
impl Operation for Unmount {
    type Outcome = io::Result<()>;
}
impl Effect for Unmount {
    type Key = Unmount;
}
```

## 2. Code that uses them

A core asks for them like any capability. This one applies a list of
mounts and, if one fails, undoes the ones it made:

```rust
# use std::path::PathBuf;
# use seam::{Effect, Operation, io};
# #[derive(Debug, Clone, PartialEq, Eq)]
# pub struct BindMount { pub source: PathBuf, pub target: PathBuf, pub read_only: bool }
# impl Operation for BindMount { type Outcome = io::Result<()>; }
# pub struct Unmount { pub target: PathBuf }
# impl Operation for Unmount { type Outcome = io::Result<()>; }
use seam::Perform;

pub fn bind_all<C>(c: &mut C, mounts: &[BindMount]) -> io::Result<()>
where
    C: Perform<BindMount> + Perform<Unmount>,
{
    for (done, mount) in mounts.iter().enumerate() {
        if let Err(e) = c.perform(mount.clone()) {
            for made in mounts[..done].iter().rev() {
                let _ = c.perform(Unmount { target: made.target.clone() });
            }
            return Err(e);
        }
    }
    Ok(())
}
```

## 3. The real handler

A handler is a type that implements the operations: `Perform<Op>` (or
`Inspect<Op>` for a query) for each, returning the operation's
`Operation::Outcome`. That is what each operation's docs show as its
result: seam's `Var` gives an `Option<OsString>`, `Now` an `Instant`, and
`BindMount` above an `io::Result<()>`.

It also implements the marker trait [`Capability`](crate::Capability),
which opts the type in to seam's lifts: with it, the handler also works
from async code, and anything it can `Inspect` it can also `Perform`.
Without it, it serves only the traits it implements itself. (Lowercase,
"a capability" is anything a core is given to perform through, such as a
handler or a root. `Capability` is the one trait a handler type
writes to get the lifts.) The real one calls the OS; with `rustix`:

```rust,ignore
pub struct Linux;
impl Capability for Linux {}

impl Perform<BindMount> for Linux {
    fn perform(&mut self, op: BindMount) -> io::Result<()> {
        rustix::mount::mount_bind(&op.source, &op.target).map_err(std::io::Error::from)?;
        // ... remount read-only if asked
        Ok(())
    }
}
impl Perform<Unmount> for Linux { /* rustix::mount::unmount */ }
```

At the edge, put it in a root next to the handler:

```rust,ignore
let mut root = seam::root![
    Std<fx::Args, fx::View, fx::OpenStdout>,
    Linux<BindMount, Unmount>,
];
run(&mut root)?;
```

This is the one place the real effect lives, so it is the one place that
is not unit tested; keep it thin.

## 4. A simulated handler

For tests, a fake that records what is mounted, and can be told to refuse
one target:

```rust
# use std::path::PathBuf;
# use seam::{Effect, Operation, io};
# #[derive(Debug, Clone, PartialEq, Eq)]
# pub struct BindMount { pub source: PathBuf, pub target: PathBuf, pub read_only: bool }
# impl Operation for BindMount { type Outcome = io::Result<()>; }
# pub struct Unmount { pub target: PathBuf }
# impl Operation for Unmount { type Outcome = io::Result<()>; }
use seam::{Capability, Perform};

#[derive(Debug, Default)]
pub struct Recorded {
    pub mounts: Vec<BindMount>,
    pub fail_on: Option<PathBuf>,
}
impl Capability for Recorded {}

impl Perform<BindMount> for Recorded {
    fn perform(&mut self, op: BindMount) -> io::Result<()> {
        if self.fail_on.as_ref() == Some(&op.target) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "mount refused"));
        }
        self.mounts.push(op);
        Ok(())
    }
}

impl Perform<Unmount> for Recorded {
    fn perform(&mut self, op: Unmount) -> io::Result<()> {
        match self.mounts.iter().rposition(|m| m.target == op.target) {
            Some(i) => {
                self.mounts.remove(i);
                Ok(())
            }
            None => Err(io::Error::new(io::ErrorKind::InvalidInput, "not mounted")),
        }
    }
}
```

A fake can be as faithful as the tests need. If it must touch the rest of
the simulated world (keep its state in a simulated file, print through the
simulated stdout), give it a clone of the test's `Sim` and perform through
that: every clone of a `Sim` is the same world. See
[roots](crate::_docs::guide::roots#parts-built-on-other-parts).

## 5. World-file blocks for it

A fake can read its own blocks of a
[world file](crate::_docs::world_files), so one file sets up, checks and
snapshots the whole simulated world, `Sim` and fakes alike. Implement
`World`: the block names it reads, `load` to set the fake up from one, and
`to_world` to write it out. Expectations are then a subset of `to_world`
with no more code; override `check` only for expectations of another shape
(something that must be absent, a list that must be exact). Read nodes
with the public `Node` and `Value`, whose checks report the line and
column of a mistake, and build them with `Node::new`:

```rust
# #[cfg(all(feature = "test", feature = "std"))] {
# use std::path::PathBuf;
# use seam::{Capability, Effect, Operation, Perform, io};
# #[derive(Debug, Clone, PartialEq, Eq)]
# pub struct BindMount { pub source: PathBuf, pub target: PathBuf, pub read_only: bool }
# impl Operation for BindMount { type Outcome = io::Result<()>; }
# #[derive(Debug, Default)]
# pub struct Recorded { pub mounts: Vec<BindMount>, pub fail_on: Option<PathBuf> }
use seam::test::world_file::{self, Node, World};

/// `mounts { bind "/srv/a" "/mnt/a" read-only=#true }`: mounts in place
/// before a run, or expected after one.
impl World for Recorded {
    const BLOCKS: &'static [&'static str] = &["mounts"];

    fn load(&mut self, block: &Node) -> world_file::Result<()> {
        for node in block.block()? {
            self.mounts.push(entry(node)?);
        }
        Ok(())
    }

    fn to_world(&self) -> Vec<Node> {
        let mut block = Node::new("mounts");
        for m in &self.mounts {
            block = block.with_child(
                Node::new("bind")
                    .with_arg(m.source.to_string_lossy().into_owned())
                    .with_arg(m.target.to_string_lossy().into_owned())
                    .with_prop("read-only", m.read_only),
            );
        }
        vec![block]
    }
}

/// One `bind SOURCE TARGET [read-only=#true]` line.
fn entry(node: &Node) -> world_file::Result<BindMount> {
    if node.name() != "bind" {
        return Err(node.unknown("`mounts`", &["bind"]));
    }
    node.arity(2, Some(2), "a source and a target")?;
    node.props_only(&["read-only"])?;
    node.no_children()?;
    Ok(BindMount {
        source: node.args()[0].string("the source")?.into(),
        target: node.args()[1].string("the target")?.into(),
        read_only: match node.prop("read-only") {
            Some(v) => v.bool("`read-only`")?,
            None => false,
        },
    })
}

// On its own, outside a root:
let mut fake = Recorded::default();
world_file::load(&mut fake, r#"mounts { bind "/srv/a" "/mnt/a" }"#).unwrap();
assert_eq!(fake.mounts.len(), 1);
world_file::check(&fake, r#"mounts { bind "/srv/a" "/mnt/a" }"#).unwrap();
let mismatch = world_file::check(&fake, r#"mounts { bind "/srv/b" "/mnt/b" }"#).unwrap_err();
assert_eq!(mismatch.failures[0].message, r#"expected `bind "/srv/b" "/mnt/b"`, found nothing"#);
# }
```

`Sim` reads its own blocks through the same trait, so anything its world
files can do, a fake of yours can do too.

## 6. Testing it in a root

Put the fake in a root beside a `Sim`, and drive both from one world file.
`load_world` and `check_world` take the effects whose parts take part, as
a tuple of keys; each block goes to the part that reads it:

```rust
# #[cfg(all(feature = "test", feature = "std"))] {
# use std::path::PathBuf;
# use seam::{Capability, Effect, Operation, Perform, io};
# use seam::test::world_file::{self, Node, World};
# #[derive(Debug, Clone, PartialEq, Eq)]
# pub struct BindMount { pub source: PathBuf, pub target: PathBuf, pub read_only: bool }
# impl Operation for BindMount { type Outcome = io::Result<()>; }
# impl Effect for BindMount { type Key = BindMount; }
# pub struct Unmount { pub target: PathBuf }
# impl Operation for Unmount { type Outcome = io::Result<()>; }
# impl Effect for Unmount { type Key = Unmount; }
# pub fn bind_all<C>(c: &mut C, mounts: &[BindMount]) -> io::Result<()>
# where C: Perform<BindMount> + Perform<Unmount> {
#     for (done, mount) in mounts.iter().enumerate() {
#         if let Err(e) = c.perform(mount.clone()) {
#             for made in mounts[..done].iter().rev() {
#                 let _ = c.perform(Unmount { target: made.target.clone() });
#             }
#             return Err(e);
#         }
#     }
#     Ok(())
# }
# #[derive(Debug, Default)]
# pub struct Recorded { pub mounts: Vec<BindMount>, pub fail_on: Option<PathBuf> }
# impl Capability for Recorded {}
# impl Perform<BindMount> for Recorded {
#     fn perform(&mut self, op: BindMount) -> io::Result<()> {
#         if self.fail_on.as_ref() == Some(&op.target) {
#             return Err(io::Error::new(io::ErrorKind::PermissionDenied, "mount refused"));
#         }
#         self.mounts.push(op);
#         Ok(())
#     }
# }
# impl Perform<Unmount> for Recorded {
#     fn perform(&mut self, op: Unmount) -> io::Result<()> {
#         let i = self.mounts.iter().rposition(|m| m.target == op.target).unwrap();
#         self.mounts.remove(i);
#         Ok(())
#     }
# }
# impl World for Recorded {
#     const BLOCKS: &'static [&'static str] = &["mounts"];
#     fn load(&mut self, block: &Node) -> world_file::Result<()> {
#         for node in block.block()? { self.mounts.push(entry(node)?); }
#         Ok(())
#     }
#     fn to_world(&self) -> Vec<Node> {
#         let mut block = Node::new("mounts");
#         for m in &self.mounts {
#             block = block.with_child(Node::new("bind")
#                 .with_arg(m.source.to_string_lossy().into_owned())
#                 .with_arg(m.target.to_string_lossy().into_owned()));
#         }
#         vec![block]
#     }
# }
# fn entry(node: &Node) -> world_file::Result<BindMount> {
#     node.arity(2, Some(2), "a source and a target")?;
#     Ok(BindMount {
#         source: node.args()[0].string("the source")?.into(),
#         target: node.args()[1].string("the target")?.into(),
#         read_only: false,
#     })
# }
use seam::effects as fx;
use seam::test::{Sim, check_world, load_world};

let mut root = seam::root![
    Sim<fx::Var>::new(),
    Recorded<BindMount, Unmount> { mounts: Vec::new(), fail_on: Some("/mnt/c".into()) },
];
load_world::<(fx::Var, BindMount), _>(&mut root, r#"
    env { var MODE test }
    mounts { bind "/srv/base" "/mnt/base" }
"#)
.unwrap();

let wanted = [
    BindMount { source: "/srv/a".into(), target: "/mnt/a".into(), read_only: false },
    BindMount { source: "/srv/c".into(), target: "/mnt/c".into(), read_only: false },
];
assert!(bind_all(&mut root, &wanted).is_err());

// The refused mount undid `/mnt/a`; the base mount is untouched.
check_world::<(BindMount,), _>(&root, r#"mounts { bind "/srv/base" "/mnt/base" }"#).unwrap();
assert_eq!(root.part::<BindMount>().mounts.len(), 1);

// The whole root, written out: the `Sim`'s blocks and the fake's.
let text = seam::test::to_world::<(fx::Var, BindMount), _>(&root);
assert!(text.contains("var MODE test"));
assert!(text.contains(r#"bind "/srv/base" "/mnt/base""#));
# }
```

A block that no listed part reads is an error ("no part of the root reads
`mount` (did you mean `mounts`?)"), and so is a block two different parts
claim. A part reached through several of the listed keys (the `Sim` above
serves many) is set up, checked and written out once.

A fake given to `load_world` or `check_world` must be `'static`: parts are
told apart by `TypeId`, so one that borrows (a `Recorded<'a>` holding a
`&'a mut Vec`) cannot take part. Own the state, or hold a clone of the
`Sim`.

## Variations

- **Async handlers.** A sync handler gets the async forms through the
  lifts, and the `Send` forms too when it is `Send` (for `Perform`) or
  `Sync` (for `Inspect`) and the operation is `Send`. One that is natively
  async implements them itself; see [below](#natively-async-handlers).
- **Effects built from other effects.** A handler can hold another
  capability and perform through it: a store kept in files is a
  `FileStore<C, F, R>` (over a filesystem `C` whose atomic files are `F`
  and read-only files `R`) whose `Put` writes through `C`'s `CreateAtomic`.
  It then runs on every handler, the simulation included, and on the
  simulated runtime and threads its interleavings are explored like any
  other. See the `custom_ops` example.
- **Another implementation of seam's own effects** (a different
  filesystem, a remote clock) implements seam's operations and is listed in
  a root under seam's keys (`fx::View`, `fx::Now`, ...) in place of a
  handler.
- **Scoped effects** of your own implement
  [`Acquisition`](crate::Acquisition), and the handler implements
  `Perform<Opening<A>>` and `Perform<Closing<A>>` (or `Inspect`, for a
  scope that changes nothing outside itself). Dropping the resource must
  roll it back; only closing commits.

## Natively async handlers

A handler over an async client (an HTTP API, a database driver) is
natively async: it implements [`AsyncPerform`](crate::future::AsyncPerform)
and [`SendPerform`](crate::future::SendPerform) for each operation, each
written out, returning `async move { .. }` over `self`. The `Send` form is
what a core bounded for a multithreaded runtime asks for; the plain one
lets a core use it where futures need not be `Send`. seam-tokio's handlers
are written this way, through a crate-private macro.

A query is implemented as [`AsyncInspect`](crate::future::AsyncInspect)
and [`SendInspect`](crate::future::SendInspect), and the perform side too,
delegating: the lift from `Inspect` to `Perform` is a blanket impl over
sync handlers, so there is no second one from `AsyncInspect` to
`AsyncPerform` (see [`future`](crate::future#native-async-implementations)).
A scope's `Opening` and `Closing` are always queries, so the same holds
for a scope served from `&self`: the `Inspect` forms, with the `Perform`
forms delegating. A scope that changes something outside itself
implements only the `Perform` forms.

The handler still implements [`Capability`](crate::Capability), so its
sync operations lift. It must not also implement a sync `Perform<Op>` for
an operation it performs natively async: with `Capability`, that sync impl
lifts to an `AsyncPerform<Op>` that conflicts with its own (`E0119`). The
same holds for queries: a sync `Inspect<Q>` beside a native
`AsyncInspect<Q>` lifts to a second `AsyncInspect<Q>`. rustc's note may
blame `Query` ("upstream crates may add a new impl of trait `Query`"),
but the conflict is the sync-to-async lift.

```rust
use std::collections::BTreeMap;
use std::future::Future;
use seam::prelude::*;

/// Read a counter.
pub struct Get(pub &'static str);
impl Operation for Get {
    type Outcome = Option<u64>;
}
impl Query for Get {}
impl Effect for Get {
    type Key = Get;
}

/// Add one to a counter, and say what it is now.
pub struct Bump(pub &'static str);
impl Operation for Bump {
    type Outcome = u64;
}
impl Effect for Bump {
    type Key = Bump;
}

/// Forget every counter. Instant, so sync.
pub struct Reset;
impl Operation for Reset {
    type Outcome = ();
}
impl Effect for Reset {
    type Key = Reset;
}

/// Stands in for a client of a remote counter service: each call would
/// await a reply.
#[derive(Debug, Default)]
pub struct Counters(BTreeMap<&'static str, u64>);
impl Capability for Counters {}

// Sync, lifted to the async forms.
impl Perform<Reset> for Counters {
    fn perform(&mut self, _: Reset) {
        self.0.clear();
    }
}

// Natively async: both forms, and no sync `Perform<Bump>`.
impl AsyncPerform<Bump> for Counters {
    fn perform_async(&mut self, op: Bump) -> impl Future<Output = u64> {
        async move {
            let n = self.0.entry(op.0).or_default();
            *n += 1;
            *n
        }
    }
}
impl SendPerform<Bump> for Counters {
    fn perform_send(&mut self, op: Bump) -> impl Future<Output = u64> + Send {
        async move {
            let n = self.0.entry(op.0).or_default();
            *n += 1;
            *n
        }
    }
}

// A query: the `Inspect` forms...
impl AsyncInspect<Get> for Counters {
    fn inspect_async(&self, op: Get) -> impl Future<Output = Option<u64>> {
        async move { self.0.get(op.0).copied() }
    }
}
impl SendInspect<Get> for Counters {
    fn inspect_send(&self, op: Get) -> impl Future<Output = Option<u64>> + Send {
        async move { self.0.get(op.0).copied() }
    }
}
// ...and the `Perform` forms, delegating.
impl AsyncPerform<Get> for Counters {
    fn perform_async(&mut self, op: Get) -> impl Future<Output = Option<u64>> {
        async move { AsyncInspect::inspect_async(&*self, op).await }
    }
}
impl SendPerform<Get> for Counters {
    fn perform_send(&mut self, op: Get) -> impl Future<Output = Option<u64>> + Send {
        async move { SendInspect::inspect_send(&*self, op).await }
    }
}

async fn hits<C>(c: &mut C) -> Option<u64>
where
    C: SendPerform<Bump> + SendPerform<Get> + SendPerform<Reset> + Send,
{
    c.perform_send(Reset).await;
    c.perform_send(Bump("hits")).await;
    c.perform_send(Bump("hits")).await;
    c.perform_send(Get("hits")).await
}

let mut root = seam::root![Counters<Get, Bump, Reset>::default()];
assert_eq!(block_on(hits(&mut root)), Some(2));
```

A part reached through a root's `Send` forms must be `'static`: the root
hands back the part's own future, which then must outlive the borrow.
`Counters` owns its state, so it is. A part that borrows works through the
plain async forms only.

## Operations that wait

An operation that can wait (for a job, a reply, a peer) can be given a
[`Timeout`](crate::ops::time::Timeout), which a core names in its bound:
`Perform<Timeout<NextJob>>`. Two things make that work, one on the
operation and one on each handler.

The operation implements [`TimesOut`](crate::ops::time::TimesOut), saying
what giving up looks like, in the operation's own outcome type. Make it
differ from the operation's other failures, so a core can tell "nothing
yet" from "never": seam's receive fails with `RecvError::Empty` when it
times out and `RecvError::Closed` when the channel is gone. An operation
that owns a value gives it back there (a timed-out send returns the
message it could not send).

Each handler implements the timed form itself, for each handle that can
time it. A sync handler implements `Perform<Timeout<Op>>`; a natively
async one implements `AsyncPerform<Timeout<Op>>` and
`SendPerform<Timeout<Op>>` instead, each written out. Not both: the sync
impl lifts to the async ones, and they would conflict (`E0119`, as
[above](#natively-async-handlers)). A handler built on another capability
(a store over seam's fs) times its waits through that capability's `Now`
and `Sleep`, not real time, so under `Sim` its timeouts are deterministic:
they fire when the simulated clock moves. That impl is a promise: **an operation that gives up had no
effect**. On an async handler it is usually a race of the untimed future
against the handler's timer, and the race drops the untimed future when
the timer wins, so the promise holds only if dropping that future mid-wait
does nothing:

- Receiving from a channel is safe to cut off. Until a value arrives,
  nothing was taken, so a receive that gives up leaves the channel as it
  was.
- Sending a request that has an effect and then awaiting the reply is
  not. The timer can win after the server took the job, and the timeout
  reports giving up though the job ran. Keep the pending reply on the
  handle instead, so the next call collects it rather than sending again,
  or do not offer the timed form.
- A request that only reads (a get, a wait for a state) is safe to cut
  off: the server may still answer, but nothing changed. The server should
  drop its waiter when the reply channel closes, so abandoned waits do not
  pile up.

Time an operation only where you have checked that, and say why in a
comment; where it cannot hold, either do not offer the timed form or
document the effect, as seam's `Wait` does (it closes the child's standard
input first, even when it gives up). A fake that never waits expires at
once, without moving any clock. DESIGN.md's "One impl per timed operation,
on purpose" says why seam has no generic impl that times every operation.

```rust
# #[cfg(feature = "time")] {
use core::time::Duration;
use seam::{Capability, Effect, Operation, Perform};
use seam::ops::time::{Timeout, TimesOut};

/// Why no job came.
#[derive(Debug, PartialEq, Eq)]
pub enum JobError {
    /// None yet; the queue is still open.
    Empty,
    /// The queue is closed and drained: none will come.
    Closed,
}

/// Take the next job, waiting for one.
pub struct NextJob;
impl Operation for NextJob {
    type Outcome = Result<u32, JobError>;
}
impl Effect for NextJob {
    type Key = NextJob;
}
/// Giving up is `Empty`: there may be a job later.
impl TimesOut for NextJob {
    type Expired = Result<u32, JobError>;
    fn timed_out(self) -> Result<u32, JobError> {
        Err(JobError::Empty)
    }
}

/// A fake queue. It never waits, so a timed take that finds nothing
/// expires at once; taking a job is all it does, so giving up has no effect.
pub struct Queue {
    jobs: Vec<u32>,
    open: bool,
}
impl Capability for Queue {}
impl Perform<Timeout<NextJob>> for Queue {
    fn perform(&mut self, op: Timeout<NextJob>) -> Result<u32, JobError> {
        match self.jobs.pop() {
            Some(job) => Ok(job),
            None if !self.open => Err(JobError::Closed),
            None => op.op.timed_out(),
        }
    }
}

/// The core says it waits with a timeout, and takes the duration from its
/// caller.
fn next<C>(c: &mut C, wait: Duration) -> Result<u32, JobError>
where
    C: Perform<Timeout<NextJob>>,
{
    c.perform(Timeout::new(wait, NextJob))
}

let mut queue = Queue { jobs: vec![7], open: true };
assert_eq!(next(&mut queue, Duration::from_secs(1)), Ok(7));
assert_eq!(next(&mut queue, Duration::from_secs(1)), Err(JobError::Empty));
queue.open = false;
assert_eq!(next(&mut queue, Duration::from_secs(1)), Err(JobError::Closed));
# }
```

A timed operation routes through a root as the operation does: listing
`NextJob` serves `Timeout<NextJob>` too.
