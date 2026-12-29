// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A port with room for many who come at once.
//!
//! Whoever has connected waits in the system until the server has time. The
//! server says how many can wait, and the standard library and tokio say 128.
//! When more come in one moment, Linux lets them try again, which takes a second
//! or longer. When a great many come, it keeps nothing of a new connection until
//! the client sends something (SYN cookies). If there is no room even then, what
//! the client sends next counts as the beginning, as long as no more than three
//! bytes are missing. So a client that sends `GET` on its own got 400 for a
//! request that was right.

use socket2::{Domain, Socket, Type};
use std::io;
use std::net::{SocketAddr, TcpListener};

/// Listens on `address`, with room for as many as the system allows. On Linux
/// that is `net.core.somaxconn`, 4096 if nobody has set it.
pub fn bind(address: SocketAddr) -> io::Result<TcpListener> {
    let socket = Socket::new(Domain::for_address(address), Type::STREAM, None)?;
    // A server that starts again gets its port, also while the system still
    // knows connections of the one before.
    socket.set_reuse_address(true)?;
    socket.bind(&address.into())?;
    // The system takes its own limit for a greater number.
    socket.listen(i32::MAX)?;
    // tokio wants it so.
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpStream};

    /// The system knows a connection for another minute, on the side that has
    /// closed it first.
    #[test]
    fn the_next_server_gets_the_port_at_once() {
        let listener = bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
        let address = listener.local_addr().unwrap();
        let client = TcpStream::connect(address).unwrap();
        listener.set_nonblocking(false).unwrap();
        let (server, _) = listener.accept().unwrap();
        drop(server);
        drop((client, listener));
        bind(address).unwrap();
    }
}
