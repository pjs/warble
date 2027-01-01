// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Nobody who runs a name server, or listens on the way there, learns whom a device looks for. This is alone in its file
//! because everyone in the same program asks the name server here.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use warble_crypto::hybrid::{Key, Seed};
use warble_crypto::{Hash, random};
use warble_net::{Here, Lead, Net, Options, Peer, pretend};

#[tokio::test(flavor = "multi_thread")]
async fn nobody_is_looked_up_by_name() {
    let s = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    pretend::set_name_server(s.local_addr().unwrap());
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let all = asked.clone();
    tokio::spawn(async move {
        let mut b = [0; 1500];
        while let Ok((n, _)) = s.recv_from(&mut b).await {
            all.lock().unwrap().push(String::from_utf8_lossy(b.get(12..n).unwrap_or_default()).into_owned());
        }
    });
    let _dht = pretend::only_dht().await;

    let secret: [u8; 32] = random();
    let away = |close| {
        let (device, address) = (Hash(random()), *iroh::SecretKey::from_bytes(&random()).public().as_bytes());
        let ties = warble_net::Finder::new(&secret, b"").ties(&device, &address, None, false);
        let key = Key::from_seed(&Seed::new()).public().clone();
        Peer { device, key, address, dial: true, close, public: true, seen: 0, ties }
    };
    let (device, key) = (Hash(random()), Key::from_seed(&Seed::new()));
    let (net, _inc) = Net::start(Options { address: secret, device, key, port: 0, outside: true }).await.unwrap();
    net.set_peers(vec![away(true), away(false)]);
    let _door = net.open_door(random(), random(), &[], false, true).await.unwrap();
    // Someone knocks at a door that isn't there, with and without the public relays.
    let door = *iroh::SecretKey::from_bytes(&random()).public().as_bytes();
    let lead = Lead { door, word: random() };
    for public in [false, true] {
        assert!(net.knock(&lead, &Here::default(), public, true, false, Duration::from_secs(4)).await.is_err());
    }
    net.stop().await;
    assert_eq!(*asked.lock().unwrap(), Vec::<String>::new());
}
