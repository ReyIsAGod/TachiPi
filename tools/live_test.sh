#!/bin/sh
# Optional end-to-end tests against the real Suwayomi-Server (need network, download ~330 MB).
#   server::tests::install_start_stop  - installs the pinned release, starts it, adds the repo, stops it
#   server::tests::windows_zip_layout  - checks the Windows .zip package layout
#   source::suwayomi::tests::live_server - needs a running server on 127.0.0.1:4567 with a series
#                                          in its "Local source" folder called "TestManga"
cargo test server:: -- --ignored --nocapture
