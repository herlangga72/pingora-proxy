# Routing and Responses

Part 3 of the [architecture guide](README.md).
Previous: [Runtime and Requests](02-runtime.md).
Next: [Admin and Nodes](04-admin-nodes.md).

This part covers backend selection, static file serving, and response
compression.

## 6. Load balancing and route updates

Routes live in:

```rust
Arc<ArcSwap<FxHashMap<String, UpstreamConfig>>>
```

Reads in the hot path call `routes.load()` and borrow the current map. Admin
changes clone the map, insert or remove one route, then `routes.store()` the new
map. There is no request-path mutex.

`LbState` is stored inside `Arc` so counters survive an `ArcSwap` reload when the
backend count is unchanged. `ensure_lb_state()` resets counters only when the
number of backends changes.

Admin writes are serialized by `write_lock: tokio::sync::Mutex<()>`. The lock
covers the clone/store/write sequence for normal route edits. The background
`protocol=auto` probe writes through the same SQLite/JSON persistence helper
separately.

Load-balancing behavior:

| Mode | State | Best for |
|---|---|---|
| `round_robin` | atomic counter | Equal-cost backends. |
| `least_conn` | per-backend atomic counter | Uneven request durations. |
| `ip_hash` | client IP hash | Sticky sessions without cookies. |
| `random` | xorshift state | Simple spread with no ordering. |

---

## 7. Static file serving

`serve_static()` is called from `request_filter()` when `static_root` is set.
The upstream is never contacted.

Path resolution in `resolve_static_path()`:

1. Remove leading `/` from the request path.
2. Reject any component that is not a normal path component. This blocks `..`
   and absolute path injection.
3. Canonicalize the configured root.
4. Join the relative path.
5. If the result is a directory, append `index.html`.
6. Canonicalize the final path.
7. Confirm the resolved path still starts with the canonical root. This blocks
   symlink escape.

Responses:

- non-`GET`/`HEAD`: `405` with `Allow: GET, HEAD`;
- missing file: `404`;
- file: `200` with a MIME type from `mime_guess`;
- `HEAD`: headers only;
- body: read in 64 KiB chunks and written to the client;
- compression: negotiated per file when the file is at least 512 bytes and the
  MIME type is compressible;
- compressed responses omit `Content-Length` and add `Content-Encoding` and
  `Vary`;
- uncompressed responses include `Content-Length`.

There is no byte-range handling in this build. A `Range` request returns the
full file.

---

## 8. Compression

`src/features/proxy/compress.rs` implements four encodings:

| Header value | Encoder | Default level |
|---|---|---|
| `gzip` | `flate2::write::GzEncoder` | 5 |
| `deflate` | `flate2::write::ZlibEncoder` | 5 |
| `br` | `brotli::CompressorWriter` | 5, window 22 |
| `zstd` | `zstd::stream::write::Encoder` | 3 |

`negotiate()` parses `Accept-Encoding`, including `q=` values and `*`. It only
returns an encoding that the route has configured. Route order breaks ties after
client q-values. `gzip: true` remains a legacy fallback when `compression` is
empty.

`Encoder::encode(input, end)` calls `write_flush` on the appropriate writer and
returns whatever bytes are currently available. At `end`, it finishes the frame.
This allows compression to stream instead of buffering the whole response.

Static and proxied responses use the same negotiation and encoder code, but
different eligibility checks:

- proxy: checks response headers and MIME type in `response_filter`;
- static: checks file size and MIME type in `serve_static`.

Compression is intentionally skipped for images, video, archives, already
encoded bodies, ranges, small bodies, and `no-transform` responses.

---
