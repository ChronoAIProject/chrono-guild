//! The connections of callers. Each ends when its reader takes nothing for too long, because what waits for that reader
//! takes memory. A stream on which nothing happens has nothing that waits, so it stays open.

use std::{
	io,
	net::SocketAddr,
	pin::Pin,
	task::{Context, Poll, ready},
	time::Duration,
};

use axum::{extract::connect_info::Connected, serve::IncomingStream};
use tokio::{
	io::{AsyncRead, AsyncWrite, ReadBuf},
	net::{TcpListener, TcpSocket, TcpStream},
	time::{Sleep, sleep},
};

use crate::{limits::count_refusal, unread::LONGEST};

/// How much the system may keep for one connection. It chooses up to 4 MiB by itself, and none of that would count as
/// unread. It also tells late that a reader took something, only after a third of this.
const IN_SYSTEM: u32 = 64 << 10;
/// Callers that wait until they are let in.
const BACKLOG: u32 = 1024;

pub struct Listener {
	inner: TcpListener,
	longest: Duration,
}

/// Where a connection comes from.
#[derive(Clone, Copy, Debug)]
pub struct Peer(pub SocketAddr);

pub struct Connection {
	stream: TcpStream,
	longest: Duration,
	/// Runs out while nothing can be written.
	stuck: Option<Pin<Box<Sleep>>>,
}

impl Listener {
	pub fn bind(address: SocketAddr) -> io::Result<Self> {
		let socket = if address.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }?;
		socket.set_reuseaddr(true)?;
		// Each connection takes this over.
		socket.set_send_buffer_size(IN_SYSTEM)?;
		socket.bind(address)?;
		Ok(Self { inner: socket.listen(BACKLOG)?, longest: LONGEST })
	}

	pub fn local_addr(&self) -> io::Result<SocketAddr> {
		self.inner.local_addr()
	}
}

impl axum::serve::Listener for Listener {
	type Io = Connection;
	type Addr = SocketAddr;

	async fn accept(&mut self) -> (Connection, SocketAddr) {
		let (stream, address) = axum::serve::Listener::accept(&mut self.inner).await;
		(Connection { stream, longest: self.longest, stuck: None }, address)
	}

	fn local_addr(&self) -> io::Result<SocketAddr> {
		self.inner.local_addr()
	}
}

impl Connected<IncomingStream<'_, Listener>> for Peer {
	fn connect_info(stream: IncomingStream<'_, Listener>) -> Self {
		Self(*stream.remote_addr())
	}
}

impl Connection {
	fn in_time(&mut self, cx: &mut Context<'_>, written: Poll<io::Result<usize>>) -> Poll<io::Result<usize>> {
		if written.is_ready() {
			self.stuck = None;
			return written;
		}
		let longest = self.longest;
		ready!(self.stuck.get_or_insert_with(|| Box::pin(sleep(longest))).as_mut().poll(cx));
		count_refusal("reader_takes_nothing");
		tracing::info!("a connection ends, because its reader takes nothing");
		// The system would otherwise go on offering the rest.
		let _ = self.stream.set_zero_linger();
		Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
	}
}

impl AsyncRead for Connection {
	fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, into: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
		Pin::new(&mut self.stream).poll_read(cx, into)
	}
}

impl AsyncWrite for Connection {
	fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, from: &[u8]) -> Poll<io::Result<usize>> {
		let written = Pin::new(&mut self.stream).poll_write(cx, from);
		self.in_time(cx, written)
	}

	fn poll_write_vectored(
		mut self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		from: &[io::IoSlice<'_>],
	) -> Poll<io::Result<usize>> {
		let written = Pin::new(&mut self.stream).poll_write_vectored(cx, from);
		self.in_time(cx, written)
	}

	/// Otherwise each answer would be copied first, and would no longer count as unread.
	fn is_write_vectored(&self) -> bool {
		self.stream.is_write_vectored()
	}

	fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
		Pin::new(&mut self.stream).poll_flush(cx)
	}

	fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
		Pin::new(&mut self.stream).poll_shutdown(cx)
	}
}

#[cfg(test)]
mod tests {
	use tokio::{
		io::{AsyncReadExt, AsyncWriteExt},
		time::timeout,
	};

	use super::*;

	const LIMIT: Duration = Duration::from_secs(1);

	/// Both ends of a connection. The reader's system takes little by itself.
	async fn pair() -> (Connection, TcpStream) {
		let mut listener = Listener { longest: LIMIT, ..Listener::bind("127.0.0.1:0".parse().unwrap()).unwrap() };
		let reader = TcpSocket::new_v4().unwrap();
		reader.set_recv_buffer_size(16 << 10).unwrap();
		let address = listener.local_addr().unwrap();
		let (reader, (connection, _)) =
			tokio::join!(reader.connect(address), axum::serve::Listener::accept(&mut listener));
		(connection, reader.unwrap())
	}

	#[tokio::test]
	async fn a_reader_that_takes_nothing_loses_the_connection() {
		let (mut connection, mut reader) = pair().await;
		let began = tokio::time::Instant::now();
		let all = vec![0; 8 << 20];
		let written = timeout(20 * LIMIT, connection.write_all(&all)).await.expect("it never ended");
		assert_eq!(written.unwrap_err().kind(), io::ErrorKind::TimedOut);
		assert!(began.elapsed() >= LIMIT);
		drop(connection);
		let ended = reader.read_to_end(&mut vec![]).await.unwrap_err();
		assert_eq!(ended.kind(), io::ErrorKind::ConnectionReset, "nothing stays with the system");
	}

	#[tokio::test]
	async fn a_slow_reader_gets_everything() {
		const SIZE: usize = 1 << 20;
		let (mut connection, mut reader) = pair().await;
		let began = tokio::time::Instant::now();
		let writes = async {
			connection.write_all(&vec![7; SIZE]).await.unwrap();
			drop(connection);
		};
		let reads = async {
			let (mut all, mut some) = (0, vec![0; 32 << 10]);
			loop {
				match reader.read(&mut some).await.unwrap() {
					0 => return all,
					count => all += count,
				}
				sleep(Duration::from_millis(80)).await;
			}
		};
		assert_eq!(tokio::join!(writes, reads).1, SIZE);
		assert!(began.elapsed() > 2 * LIMIT, "it took longer than a reader may take nothing");
	}

	#[tokio::test]
	async fn a_quiet_connection_stays_open() {
		let (mut connection, mut reader) = pair().await;
		for _ in 0..2 {
			connection.write_all(b"new").await.unwrap();
			reader.read_exact(&mut [0; 3]).await.unwrap();
			sleep(LIMIT + LIMIT / 2).await;
		}
	}
}
