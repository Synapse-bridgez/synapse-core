# IP Filtering

The IP filter middleware restricts callback requests to a configured allow list of
client IP addresses. Requests from addresses that do not match any entry are
rejected with `403 Forbidden`.

## Configuration format

Allow-list entries are parsed with `ipnet::IpNet` (see `parse_cidrs` in
`src/middleware/ip_filter.rs`). Each entry must be a valid CIDR string:

- **IPv4 CIDR ranges** — e.g. `203.0.113.0/24`. The prefix length must be
  between `0` and `32`.
- **IPv6 CIDR ranges** — e.g. `2001:db8::/32`. The prefix length must be
  between `0` and `128`.
- **Single addresses** — a bare address is accepted as a host route, e.g.
  `203.0.113.10` (equivalent to `203.0.113.10/32`) or `2001:db8::1`
  (equivalent to `2001:db8::1/128`).

### Rejection behaviour

- Any entry that is not a valid CIDR (malformed address, out-of-range prefix
  such as `10.0.0.0/33`, or garbage text) causes startup to fail. The error
  message names the offending entry, e.g.
  `invalid CIDR entry '10.0.0.0/33': ...`.
- Entries are **not** silently dropped; a single bad entry rejects the whole
  configuration.
- IPv4 and IPv6 entries are matched independently: an IPv6 client is denied in
  allow-list mode unless an IPv6 entry (or a covering IPv6 prefix) is listed.
- When the allow list is set to `Any`, all client addresses are permitted and
  no CIDR parsing is performed.

### Example

Valid allow list:

```toml
allowed_ips = ["203.0.113.0/24", "2001:db8::/32", "198.51.100.7"]
```

Rejected configuration (startup fails, naming the bad entry):

```toml
allowed_ips = ["203.0.113.0/24", "10.0.0.0/33"]
# error: invalid CIDR entry '10.0.0.0/33': ...
```

## Client IP resolution

The client IP is taken from the `X-Forwarded-For` header when present, using the
`trusted_proxy_depth` setting to pick the correct hop; otherwise the peer
address from the connection is used. Entries in `X-Forwarded-For` may be plain
IP addresses or `ip:port` socket addresses.

## Known gaps

- Validation happens only when the allow list is parsed; there is no separate
  runtime re-validation of entries.
- Hostnames and DNS names are not supported — only IP addresses and CIDR
  ranges.
