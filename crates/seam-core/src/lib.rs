//! Sans-effect capability traits.
//!
//! Every effect (I/O, time, randomness, shared state) is described by an
//! [`Operation`] type. Code that needs an effect asks for the capability to
//! run it, as a trait bound:
//!
//! - [`Inspect<Q>`] runs a side-effect-free [`Query`] through `&self`.
//! - [`Perform<O>`] runs any operation through `&mut self`.
//!
//! A type that opts in with [`Capability`] (every handler does) and can
//! inspect a query can also perform it, so a stronger capability is
//! accepted wherever a weaker one is required, the way `&mut T` reborrows
//! as `&T`.
//!
//! The core of a program is written against these bounds and never touches
//! the outside world directly. Real implementations (`seam_std::Std`,
//! `seam_tokio::Tokio`, `seam_smol::Smol`, published as `seam-rs-std`,
//! `seam-rs-tokio` and `seam-rs-smol`) or a simulation (`seam_test::Sim`,
//! published as `seam-rs-test`) are plugged in at the edge.
//!
//! # A whole program in miniature
//!
//! Define the operations, write the core against them, then give it a real
//! implementation in production and a fake in tests:
//!
//! ```
//! use seam_core::prelude::*;
//!
//! // 1. Operations: one type per effect, each naming its outcome.
//! struct Load;
//! impl Operation for Load {
//!     type Outcome = Option<u64>;
//! }
//! impl Query for Load {} // read-only
//!
//! struct Store(u64);
//! impl Operation for Store {
//!     type Outcome = ();
//! }
//!
//! // 2. The core: pure logic. Its bounds say it can load and store a
//! //    counter, and nothing else.
//! fn bump<C: Perform<Load> + Perform<Store>>(c: &mut C) -> u64 {
//!     let next = c.perform(Load).unwrap_or(0) + 1;
//!     c.perform(Store(next));
//!     next
//! }
//!
//! // 3. An implementation. In production this might be a file or a
//! //    database; here it is a test fake.
//! #[derive(Default)]
//! struct Memory(Option<u64>);
//! impl Capability for Memory {} // opts in to the lifts: its `Inspect` is a `Perform` too
//! impl Inspect<Load> for Memory {
//!     fn inspect(&self, _: Load) -> Option<u64> {
//!         self.0
//!     }
//! }
//! impl Perform<Store> for Memory {
//!     fn perform(&mut self, op: Store) {
//!         self.0 = Some(op.0);
//!     }
//! }
//!
//! let mut store = Memory::default();
//! assert_eq!(bump(&mut store), 1);
//! assert_eq!(bump(&mut store), 2);
//! ```
//!
//! `Memory` implements `Inspect<Load>`, not `Perform<Load>`, yet `bump`
//! accepts it: the blanket impl lifts every inspect to a perform.
//!
//! # What is and is not an effect
//!
//! An effect is anything that escapes unique ownership: I/O, clocks,
//! randomness, shared or interior-mutable state. Mutation through `&mut` is
//! not an effect: the borrow checker already makes it visible in signatures.
//! Control effects (errors, early return, suspension) use `Result` and
//! futures as usual.
//!
//! # Where to go next
//!
//! - [`ops`]: ready-made operation types for files, sockets, clocks,
//!   randomness, the environment, processes, stdio, signals, tasks (`rt`),
//!   and channels and shared cells (`sync`), behind feature flags.
//! - [`future`]: async capabilities, and [`block_on`](future::block_on).
//! - [`acquire`]: resources (files, sockets, tasks), which a core can only
//!   use inside a scope that commits on success and rolls back on error,
//!   panic or cancellation.
//! - [`io`]: seam's own I/O error, the same with or without std.
//! - [`prelude`]: all the traits in one import.
//!
//! # Features
//!
//! This crate is `no_std` with no dependencies. Each operation group is a
//! feature. `time`, `random`, `io`, `net`, `io-std`, `signal`, `rt` and
//! `sync` need no std; `fs`, `process` and `env` need std's types (`Path`,
//! `Command`, `OsString`) and turn on `std`. `alloc` adds the operations
//! that return owned data (`read_to_end`, `read_file`, `resolve`, ...),
//! each of which has a buffer-filling primitive beneath it, and boxed
//! tasks.
//! `full` turns on every group. With `std`, [`block_on`](future::block_on)
//! parks the thread instead of spinning.
#![forbid(unsafe_code)]
#![no_std]

#[cfg(feature = "alloc")]
extern crate alloc;
#[cfg(any(feature = "std", test))]
extern crate std;

pub mod acquire;
mod capability;
pub mod future;
pub mod io;
mod operation;
pub mod ops;
pub mod prelude;
mod rejected;
pub mod root;
mod three_ways;

pub use acquire::{
    Acquisition, AsyncLend, AsyncProvide, Closing, Lend, Opening, Provide, SendLend, SendProvide,
    SendScope, Token,
};
pub use capability::{Capability, Inspect, Perform};
pub use operation::{Operation, Query};
pub use rejected::Rejected;
pub use root::{Effect, Pick, Root, effects};
