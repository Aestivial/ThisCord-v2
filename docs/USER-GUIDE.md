# User guide

## Start a game-night call

Everyone opens the same Windows `ThisCord.exe` and enters a display name.
Only the person hosting needs to set up a reachable address. Use the LAN or
internet steps below. Other players can paste the host's invite directly.

- For two players, the host copies their friend invite. The other player opens
  **Join with invite** and pastes it. Both use **Start call** in the friend
  conversation.
- For three to eight players, choose **Host a room**, copy the room invite, and
  share it privately. Friends use **Join with invite**, then everyone opens the
  same voice channel and clicks **Join voice**. The host keeps ThisCord open.

Everyone starts muted. Click **Unmute**, then hold **Right Ctrl** to speak, even
when the game has focus. In **Settings**, opt into **Voice activation** for
capture. Use headphones to avoid sending game audio or friends' voices back into
the call.

## LAN setup

1. Allow ThisCord through Windows Firewall for the network profile you trust.
2. In **Connection setup**, keep UDP port `7462` or choose another free UDP port.
3. Select **Use my LAN address**, then check that the address is on the same
   network as your friends. You can also enter `<LAN-IP>:<port>` manually.
4. Create the community or friend invite and share it privately.
5. The other person pastes the invite in **Join with invite**.

No router port forward is normally needed when both devices are on the same LAN,
though guest Wi-Fi client isolation can still block direct connections.

## Internet setup

1. Give the host computer a stable LAN address or DHCP reservation.
2. Forward the chosen **UDP** port on the router to that computer.
3. Allow the same UDP port in Windows Firewall.
4. Advertise the router's public IP and port, such as
   `203.0.113.10:7462`, then create a fresh invite.
5. Test from a different internet connection. Testing through the same router
   can fail when the router lacks NAT loopback even though outside access works.

If the ISP uses CGNAT, the router does not have a usable public IP, or UDP is
blocked, direct connection may be impossible. ThisCord has no relay fallback.

## Friends and communities

A friend invite creates a direct relationship used for private DMs and calls.
A community invite joins the host's private group. Communities support text and
voice channels for up to eight people total, including the host. The community
is offline when its host exits.

The host can remove members and use the visible **Refresh invites** and
**Revoke all invites** controls. Refresh replaces every outstanding invite with
fresh tokens. A community invite can be reused by multiple members before it
expires. Revoke invalidates outstanding invites for future admissions; it does
not disconnect members who already joined. Expired, revoked, malformed,
wrong-purpose, and banned-identity attempts are rejected. Since the host routes
community traffic, do not put content in a community that its host must not be
able to access.

**Disconnect** closes active links and stops this device from listening. It also
clears the displayed invites. To bring a host back online, open **Connection
setup** and save its numeric IP socket address and bind port again.

## Voice controls

Microphone capture is opt in. When open mic is disabled, hold Right Ctrl to talk
while unmuted. **Mute** stops sending microphone audio. **Deafen** suppresses
local playback. The output volume and input threshold are available in settings.

For a first call, use headphones, verify the selected Windows input/output
devices, and test with two people before joining a larger community channel.
