# BearSSL, the part μCore's HTTPS front uses

[BearSSL](https://www.bearssl.org/) by Thomas Pornin, MIT licence
(`LICENSE.txt`), at commit `7bea48e5e850ab4cafbe68d3765cdaba13a86d6f`
(2026-04-06) of `https://www.bearssl.org/git/BearSSL`.

Only what a TLS 1.2 server with one P-256 certificate, ChaCha20-Poly1305 and
AES-128-GCM links: 45 of BearSSL's source files, the headers, `inner.h` and
`config.h`, unchanged. Built only with the firmware's `https` feature, by
`build.rs`, with `../tls/front.c` (the configuration and the calls μCore makes).

To take a newer BearSSL: compile all of it for the chip, link `front.c`
against it as an archive with `-Wl,--gc-sections -Wl,-Map,...`, and copy the
archive members the map lists, as these were.

In μCore's firmware, the HTTPS front with the port mapping comes to +45 to
+51 KB of flash on an ESP32-S3 (Espressif's GCC) and +49 to +57 KB on an
ESP32-C6 (clang), without and with Wi-Fi, and
about 13 KB of RAM per connection, with 8 KB records (`front.c` says why).
