# Security and privacy model

## Protected properties

- TLS 1.3 encrypts each QUIC connection in transit.
- Certificate fingerprints in invites pin the intended destination identity.
- Mutual certificate presentation gives each connection a stable peer ID.
- Sender attribution is derived from the authenticated connection.
- Random 256-bit invite capabilities expire after 15 minutes and can be
  refreshed or revoked; the host retains token hashes rather than plaintext
  tokens. Community capabilities are reusable before expiry, subject to member
  limits and bans.
- Windows DPAPI protects identity and profile files at rest for the current
  Windows user.
- Admission deadlines, bounded decoding, size limits, participant limits, and
  bounded queues limit unauthenticated and accidental resource consumption.

## Trust boundaries

A direct friend DM or call is carried only on the authenticated connection to
that friend. The recipient still controls their own device and can save or
record content.

A community host is trusted to enforce membership and routing. The host receives
and routes community messages and voice, so the host can access community
plaintext. Community communication must not be described as end-to-end
encrypted against the host.

Windows DPAPI does not protect data after the same Windows account or process is
compromised. TLS and certificate pinning do not protect an endpoint that already
has malware. Invites are bearer capabilities: a recipient can copy them until
they expire or are revoked. Refreshing or revoking an invite invalidates it for
future admissions only; it does not disconnect an already admitted peer.

Invite parsing rejects oversized encoded and decoded input before it can drive
unbounded allocation. Decoded invites must have version 2, a reachable numeric
IP socket address, a 32-byte certificate hash, a bounded 256-bit capability
token (or the empty approved-friend reconnect form), and a valid purpose and
community identifier.

## Metadata and availability

Direct peers and community hosts see peer IP addresses as required for direct
networking. Community members depend on the host's device, internet connection,
and port forwarding. There is no anonymity layer, traffic-shape hiding,
multi-device account recovery, offline delivery, managed backup, abuse response
service, STUN/TURN relay, or denial-of-service protection beyond local bounds.

CGNAT, symmetric NAT, restrictive firewalls, and networks that block UDP can
make a connection impossible. This is a product limit, not an authentication
failure.

## Operator guidance

- Share invites through a trusted channel and revoke them after use. Malformed,
  wrong-purpose, expired, revoked, and banned-identity admissions are rejected.
- Forward only the selected UDP port; do not expose unrelated services.
- Keep Windows, audio drivers, and ThisCord updated.
- Treat exported logs and screenshots as sensitive because they can contain
  names, IPs, messages, or invite material.
- Remove local profile data using the app or the documented data directory;
  deleting an application binary does not remove separately stored data.

## Out of scope for the initial release

Formal verification, third-party cryptographic audit, hostile-host protection
inside communities, anonymity, guaranteed delivery, recovery from a stolen
Windows session, and availability against sustained denial of service are not
claimed.
