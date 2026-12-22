//! How pushes use connections.

mod support;

use std::{
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering::Relaxed},
	},
	time::Duration,
};

use axum::{Router, body::Body, serve::ListenerExt};
use guild_client::contract::runtime::Delivery;
use support::*;

/// A receiver whose answer has a body that comes a little after its head.
#[tokio::test(flavor = "multi_thread")]
async fn pushes_share_a_connection_whatever_the_receiver_answers() -> Outcome {
	let guild = Guild::start(1).await?;
	let (opened, asked) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
	let (connections, requests) = (opened.clone(), asked.clone());
	let answer = move || {
		requests.fetch_add(1, Relaxed);
		async {
			Body::from_stream(futures_util::stream::once(async {
				tokio::time::sleep(Duration::from_millis(5)).await;
				Ok::<_, std::io::Error>("thanks")
			}))
		}
	};
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
	let delivery = Delivery::Push { url: format!("http://{}", listener.local_addr()?), max_batch: Some(1) };
	let listener = listener.tap_io(move |_| {
		connections.fetch_add(1, Relaxed);
	});
	tokio::spawn(async move { axum::serve(listener, Router::new().fallback(answer)).await });
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, delivery, 1, 1).await?;
	for _ in 0..10 {
		office.assign(0).await?;
	}
	settled(&guild, &office).await?;
	assert!(asked.load(Relaxed) >= 20, "{asked:?} pushes");
	assert_eq!(opened.load(Relaxed), 1, "{asked:?} pushes");
	guild.clean().await
}
