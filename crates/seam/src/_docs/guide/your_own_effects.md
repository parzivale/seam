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

A handler is a type that implements the operations, and
[`Capability`](crate::Capability) to opt in to seam's lifts (so it also
works from async code, and anything it can `Inspect` it can also
`Perform`). The real one calls the OS; with `rustix`:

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

## Variations

- **Async handlers** implement `AsyncInspect` / `AsyncPerform`, and the
  `Send` forms for multithreaded runtimes, returning
  `impl Future<Output = ..> + Send`. A sync handler gets the async forms
  through the lifts, and the `Send` forms too when it is `Send` (for
  `Perform`) or `Sync` (for `Inspect`) and the operation is `Send`.
- **Effects built from other effects.** A handler can hold another
  capability and perform through it: a store kept in files is a
  `FileStore<C>` whose `Put` writes through `C`'s `CreateAtomic`. It then
  runs on every handler, the simulation included, and on the simulated
  runtime and threads its interleavings are explored like any other. See
  the `custom_ops` example.
- **Another implementation of seam's own effects** (a different
  filesystem, a remote clock) implements seam's operations and is listed in
  a root under seam's keys (`fx::View`, `fx::Now`, ...) in place of a
  handler.
- **Scoped effects** of your own implement
  [`Acquisition`](crate::Acquisition), and the handler implements
  `Perform<Opening<A>>` and `Perform<Closing<A>>` (or `Inspect`, for a
  scope that changes nothing outside itself). Dropping the resource must
  roll it back; only closing commits.

## Operations that wait

An operation that can wait (for a job, a reply, a peer) can be given a
[`Timeout`](crate::ops::time::Timeout), which a core names in its bound:
`Perform<Timeout<NextJob>>`. Two things make that work, one on the
operation and one on each handler.

The operation implements [`TimesOut`](crate::ops::time::TimesOut), saying
what giving up looks like, in the operation's own outcome type. An
operation that owns a value gives it back there (a timed-out send returns
the message it could not send).

Each handler implements `Timeout<Op>` itself, for each handle that can
time it. That impl is a promise: **an operation that gives up had no
effect**. On an async handler it is usually a race of the untimed future
against the handler's timer, and the race drops the untimed future when the
timer wins, so it holds only if dropping that future partway does nothing:
a reply already read, a request already sent, a value already taken would
all be lost. Time an operation only where you have checked that, and say
why in a comment; where it cannot hold, either do not offer the timed form
or document the effect, as seam's `Wait` does (it closes the child's
standard input first, even when it gives up). A fake that never waits
expires at once, without moving any clock.

```rust
# #[cfg(feature = "time")] {
use core::time::Duration;
use seam::{Capability, Effect, Operation, Perform};
use seam::ops::time::{Timeout, TimesOut};

/// Take the next job, waiting for one.
pub struct NextJob;
impl Operation for NextJob {
    type Outcome = Option<u32>;
}
impl Effect for NextJob {
    type Key = NextJob;
}
/// Giving up is no job.
impl TimesOut for NextJob {
    type Expired = Option<u32>;
    fn timed_out(self) -> Option<u32> {
        None
    }
}

/// A fake queue. It never waits, so a timed take that finds nothing
/// expires at once; taking a job is all it does, so giving up has no effect.
pub struct Queue(Vec<u32>);
impl Capability for Queue {}
impl Perform<Timeout<NextJob>> for Queue {
    fn perform(&mut self, op: Timeout<NextJob>) -> Option<u32> {
        self.0.pop().or_else(|| op.op.timed_out())
    }
}

/// The core says it waits with a timeout, and takes the duration from its
/// caller.
fn next<C: Perform<Timeout<NextJob>>>(c: &mut C, wait: Duration) -> Option<u32> {
    c.perform(Timeout::new(wait, NextJob))
}

let mut queue = Queue(vec![7]);
assert_eq!(next(&mut queue, Duration::from_secs(1)), Some(7));
assert_eq!(next(&mut queue, Duration::from_secs(1)), None);
# }
```

A timed operation routes through a root as the operation does: listing
`NextJob` serves `Timeout<NextJob>` too.
