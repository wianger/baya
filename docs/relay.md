# Private iroh relay

Cockpit devices first try a direct path (LAN or hole-punched). When neither
works, their QUIC connection runs through a relay. A relay only forwards
ciphertext between endpoint ids; the Hello handshake and the Trust Ring
(design §4) are end to end, so a relay cannot impersonate or read anything.
n0's public relays stay configured as a fallback; a private relay adds a
nearby, uncontended path.

## Requirements

- A small Linux VPS with a public IPv4 (and IPv6 if available), the same
  machine that later runs `push-relay` (design §6).
- A DNS name pointing at it, e.g. `relay.example.com`.
- Open ports: TCP 80 (ACME and captive-portal probe), TCP 443 (relay),
  UDP 7842 (QUIC address discovery).

## Install

The relay version follows the `iroh` version in the workspace `Cargo.toml`.

```sh
cargo install iroh-relay --version =1.6.0 --features server --locked
sudo install -m 0755 ~/.cargo/bin/iroh-relay /usr/local/bin/
sudo install -d -m 0755 /etc/iroh-relay
sudo install -m 0644 deploy/iroh-relay/iroh-relay.toml /etc/iroh-relay/
sudoedit /etc/iroh-relay/iroh-relay.toml   # hostname, relay_urls, contact
sudo install -m 0644 deploy/iroh-relay/iroh-relay.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now iroh-relay
```

The unit runs as a dynamic user with `CAP_NET_BIND_SERVICE` only; Let's
Encrypt certificates live in `/var/lib/iroh-relay/certs`.

## Check

```sh
systemctl status iroh-relay
curl -sI https://relay.example.com/            # 200 from the relay
curl -s 127.0.0.1:9090/metrics | head          # local only
```

Then give the URL to every device: `Network::internet(vec!["https://relay.example.com/".into()])`
(P7 moves this into `cockpitd` and app settings). A host's enrollment ticket
carries its relay URLs, so a freshly enrolled phone reaches it at once.
The app's diagnostics line shows `relay` while a connection uses it.

## Access

`access = "everyone"` with per-client rate limits: the relay carries only
end-to-end encrypted traffic, and an allowlist of endpoint ids would need a
relay reconfiguration on every enrollment. iroh-relay also offers
`shared_token`; adopt it only after verifying that iroh clients carry a
token in the relay URL.
