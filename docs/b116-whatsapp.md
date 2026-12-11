# B-116 WhatsApp – spike (2026-12-11)

Spike `spike/wa` (whatsapp-rust 0.8, MIT): links as a device, loads history, counts events
(prints counts only, never text, names or numbers). Store `$XDG_STATE_HOME/luneo/whatsapp-spike/wa.db`
(dir 0700), QR as PNG next to it. SIGUSR1 prints stats, SIGUSR2 sends a test text to the account's
own chat only, SIGTERM stops.

## Results (KC's account, X13)
- Linking: the first try asked for the full-sync device row (`PlatformType::UWP`,
  `require_full_sync`, `full_sync_days_limit`) with os "luneo" and without `on_demand_ready`:
  the phone said "couldn't link device, try again later" and the client saw no event at all.
  The browser row (`PlatformType::Chrome`, os "luneo") linked at once; the phone lists it as
  "Google Chrome (luneo)".
- History (recent sync, browser row): 3 s after pairing 42 chats / 712 messages (326 KB
  decompressed) in 5 chunks (status, push names, bootstrap, non-blocking, recent 100 %).
  Older messages need on-demand history requests (not tried yet).
- Restart reuses the session: connected 0.6 s after start, no QR.
- Self-chat send: server ack after 219 ms.
- Cost while connected and idle: Pss 18.0 MB (Pss_Anon 4.8 MB, the rest is the 18 MB binary),
  5 threads, 0.53 wakeups/s (keepalive), CPU 0.000 %. Store 1.9 MB.

## Pitfalls
- The library's default `PresencePolicy::Automatic` announces the account online on every
  connect: contacts see it online and the phone stops notifying. luneo must use `Manual`
  (set before the first connect) and only send `available` while the user reads a chat.
- Don't retry a failed link in quick succession: WhatsApp rate-limits linking.
