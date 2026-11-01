# Testing

`seam::test::Sim` is a simulated world that implements every operation
whose feature is enabled (without `std`, it is only a virtual clock and
seeded random numbers). A test sets the world up, hands it to the core in place of a
real handler, and checks what the core left behind. Its only real effect is
allocation.

## Determinism

Everything in a `Sim` is decided by its seed and the calls made on it. The
same seed and the same calls give the same random numbers, the same clock
readings and the same results, in the same order, on every machine. The
simulated runtime and threads take a second seed, for their schedule: see
[seeds](#seeds-and-replaying-a-failure).

```rust
# #[cfg(all(feature = "test", feature = "random"))] {
use seam::ops::random::random_u64;
use seam::test::Sim;

let a = random_u64(&mut Sim::with_seed(7));
let b = random_u64(&mut Sim::with_seed(7));
assert_eq!(a, b);
# }
```

## Arranging and asserting

`Sim` has plain methods, outside the capability system, for the test's own
use. Each group needs its seam feature.

| Group | Arrange | Assert |
|---|---|---|
| time | `advance`, `set_wall_clock` | inspect `Now`, `WallClock` |
| random | `with_seed`, `set_seed` | |
| fs | `add_file`, `add_dir` | `file`, `exists` |
| env | `set_var`, `remove_var`, `set_args`, `set_current_dir`, `set_temp_dir` | inspect `Var` |
| net | `add_host` | connect to what the core bound |
| io-std | `feed_stdin` | `stdout`, `stderr`, `take_stdout`, `take_stderr` |
| process | `on_command`, `on_command_with_stdin`, `script_command` | `invocations` |
| signal | `raise_ctrl_c` | |
| rt | `set_parallelism`; hand the `Sim` to `rt::Runtime` or `threads::Threads` (`new`, `with_seed`) | their `with_sim` |

The setters return `&mut Sim`, so they chain. `Sim::run(core)` runs a
closure on the world and returns it, for one-line tests:

```rust
# #[cfg(all(feature = "test", feature = "fs"))] {
use seam::ops::fs::write_file;
use seam::test::Sim;

let sim = Sim::new().run(|sim| write_file(sim, "/tmp/out", "ok").unwrap());
assert_eq!(sim.file("/tmp/out").unwrap(), b"ok");
# }
```

A fresh world's clock reads `Instant::EPOCH`, its wall clock the Unix
epoch, its current directory is `/`, and its filesystem holds `/` and
`/tmp`.

## What the simulation does

- **Time.** A virtual monotonic clock and wall clock. `Sleep` advances both
  and returns at once.
- **Files.** An in-memory tree. Errors match a real system (`NotFound`,
  `IsADirectory`, `NotADirectory`, `DirectoryNotEmpty`, ...), handles
  survive renames as on Unix, an atomic file's temporary file is visible
  until its scope ends, and directories list in name order. No symlinks or
  permissions.
- **Network.** In-memory TCP and UDP, with a hosts table for name
  resolution.
- **Environment and stdio.** Configured variables, arguments and
  directories; scripted stdin, captured stdout and stderr.
- **Processes.** Commands are answered by scripted handlers and logged; a
  command with no handler fails with `NotFound`.
- **Signals.** `raise_ctrl_c` queues a Ctrl-C for `CtrlC` to take.

```rust
# #[cfg(all(feature = "test", feature = "process"))] {
use std::process::Command;
use seam::prelude::*;
use seam::ops::process::{Output, RunCommand};
use seam::test::Sim;

let mut sim = Sim::new();
sim.on_command("git", |_cmd| {
    Ok(Output { code: Some(0), stdout: b"clean\n".to_vec(), stderr: Vec::new() })
});
let out = sim.perform(RunCommand(Command::new("git"))).unwrap();
assert_eq!(out.stdout, b"clean\n");
assert_eq!(sim.invocations()[0].program, "git");
# }
```

## Nothing waits

Used directly, a `Sim` never blocks. An operation that would wait on a real
system (reading an empty socket, accepting with no pending connection,
waiting for a Ctrl-C that was never raised) fails with
`io::ErrorKind::WouldBlock`. A `Timeout` that cannot finish at once expires
at once, with the operation's give-up outcome (`TimedOut` for I/O, `Empty`
for a receive, `Full` for a send), and the clock does not move. For cores
whose tasks or threads wait on each other, run them on the simulated
runtime or threads, where those operations suspend until another task makes
them possible: see [the async guide](crate::_docs::guide::async_and_concurrency).

## World files

A world file describes the starting world, and what it should look like
afterwards, in KDL:

```rust
# #[cfg(all(feature = "test", feature = "fs", feature = "env", feature = "io-std"))] {
use seam::test::Sim;

let mut sim = Sim::from_world(r#"
    env { var USER ada }
    fs { dir "/home/ada" { file notes.txt "buy milk" } }
"#).unwrap();
seam::ops::fs::write_file(&mut sim, "/home/ada/done.txt", "milk").unwrap();
sim.assert_world(r#"
    fs {
        file "/home/ada/done.txt" "milk"
        file "/home/ada/notes.txt" "buy milk"
    }
"#);
# }
```

`check_world` returns every failed expectation with its line, and
`assert_world` panics with them. `to_world` writes the whole world out in
the same format, for a snapshot or a diff. See
[the format](crate::_docs::world_files) for every directive.

## Simulated parts of your own

A fake of a program's own effect is a part of a root beside the `Sim`, and
can read its own world-file blocks: see
[effects of your own](crate::_docs::guide::your_own_effects).

## Checking a fake against the real thing

Effect laws (writing a file then reading it gives back what was written;
`put` then `get` returns the value) are checked as tests. Writing the test
once, generically, and running it on a real handler in a temporary
directory and on the `Sim` checks both, and keeps the simulation honest:

```rust,ignore
fn write_then_read<C, F, W>(c: &mut C, path: &str)
where
    C: for<'a> Lend<View<'a, F>> + for<'a> Provide<Open<'a, WriteOnly, W>>,
    F: for<'a> Inspect<ReadAt<'a>>,
    W: for<'a> Perform<Write<'a>>,
{
    write_file(c, path, "hello").unwrap();
    assert_eq!(read_to_string(c, path).unwrap(), "hello");
}

write_then_read(&mut Sim::new(), "/tmp/law");
write_then_read(&mut Std, temp_dir.join("law").to_str().unwrap());
```

## Keeping tests fast

Simulated time costs nothing, so a test of a retry loop with an hour of
backoff runs instantly, and a test of a race sweeps dozens of seeds in
milliseconds. Prefer many small seeded runs over one long one, so that a
failure points at one short run to replay.

## Seeds, and replaying a failure

There are two kinds of seed, and they choose different things:

- **The schedule.** `Threads::with_seed(sim, seed)` and
  `Runtime::with_seed(sim, seed)` choose which runnable thread or ready
  task goes next. `new` uses seed 0, and `seed()` reads it back.
- **Random numbers.** `Sim::with_seed(seed)` (or `set_seed`, or a world
  file's `seed` block) chooses what `RandomU64` and `FillRandom` return. A
  schedule seed never changes them.

A deadlock names its schedule seed. `Threads::run` panics with

```text
seam-test: deadlock: the main thread and 0 other thread(s) are all blocked, and no timer is set (schedule seed 7; replay with `Threads::with_seed(sim, 7)`)
```

and `Runtime::block_on` with

```text
seam-test: deadlock: the main future and 0 task(s) are all waiting, and no timer is set (schedule seed 7; replay with `Runtime::with_seed(sim, 7)`)
```

(`try_run` and `try_block_on` return the `Deadlock` instead, whose message
is the part before the parenthesis.) An assertion knows nothing of seeds,
so put the seed in its message, and replay the run with the same one:

```rust
# #[cfg(all(feature = "test", feature = "rt", feature = "sync"))] {
use seam::prelude::*;
use seam::ops::sync::{Load, Share, Update};
use seam::ops::task::{Join, Spawn};
use seam::test::Sim;
use seam::test::threads::sync::Shared;
use seam::test::threads::{JoinHandle, Threads};

for seed in 0..32 {
    let count = Threads::with_seed(Sim::new(), seed).run(|mut sim| {
        let mut cell: Shared<u32> = sim.perform(Share::new(0));
        let mut other = cell.clone();
        let bump = Spawn::<_, JoinHandle<()>>::new(move || {
            other.perform(Update::new(&mut |n: &mut u32| *n += 1));
        });
        sim.acquire(bump, |_, thread| {
            cell.perform(Update::new(&mut |n: &mut u32| *n += 1));
            thread.perform(Join::new())
        })
        .unwrap();
        cell.inspect(Load::new())
    });
    // On failure: "seed 5", and `Threads::with_seed(Sim::new(), 5)`
    // replays exactly that interleaving.
    assert_eq!(count, 2, "seed {seed}");
}
# }
```

When a test also draws random numbers, sweep or report both seeds.
