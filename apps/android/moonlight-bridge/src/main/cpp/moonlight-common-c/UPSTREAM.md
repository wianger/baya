# Upstream

Vendored byte for byte, only the files the build uses; nothing here is
edited. To update, replace the files from the commits below and change them
here.

| Directory | Repository | Commit |
|---|---|---|
| `src/` | https://github.com/moonlight-stream/moonlight-common-c | `ff760406382ab819c1d371e954ac6a3de4f9984a` |
| `enet/` | https://github.com/cgutman/enet | `dc2b340ad5014bdda041b331a118410569475e04` |
| `nanors/` | https://github.com/sleepybishop/nanors | `a9b1636f9c98dbfdd0daeaf6982ccd24d1c30f29` |

moonlight-common-c is GPL-3.0 (`LICENSE.txt`); enet and nanors are MIT
(their `LICENSE` files). TF-PSA-Crypto (Apache-2.0 or GPL-2.0-or-later) and
Opus (BSD-3-Clause) are fetched by `../CMakeLists.txt` at pinned SHA-256s,
not vendored.
