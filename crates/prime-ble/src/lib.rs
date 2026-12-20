//! BlueZ transport and session for Anker Prime chargers.
//!
//! [`Session::establish`] connects to a charger by Bluetooth address, runs the
//! A2687 handshake ([`prime_proto::handshake`]) with the caller's Anker account
//! ID, and returns a session that can send further requests and receive
//! replies and pushes.
//!
//! Every frame this crate writes, handshake included, first passes the
//! caller's [`Allowlist`]. A binary that must never send a given opcode simply
//! leaves it out of its list.

pub mod allowlist;
pub mod link;
pub mod scan;
pub mod session;

pub use allowlist::{Allowlist, Refused};
pub use bluer::Address;
pub use link::{parse_address, ConnectOptions};
pub use session::{Error, Incoming, Session};
