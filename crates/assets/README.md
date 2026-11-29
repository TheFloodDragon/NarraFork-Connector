# Public frontend asset store

This library indexes native, verified, anonymous GET responses. It never serves an online WebView request, installs a service worker, starts a listener, follows a redirect or runs remote JavaScript. `nativeReplacement` is always `false`.

Adapters may observe an existing eligible response and tee its body into `stage`. Only a host that proves exclusive ownership of that exact request may claim a native download. Default: no native downloader. Disconnect, metered networking and pause cancel active leaders. The transport must cancel or time out a blocked read.

Keep the original web cache/network for unknown ownership, private or authenticated browsing, forced reloads, redirects, query/ticket URLs, development or unsupported entries, ranges, unsupported MIME/encoding/cache policy, missing or corrupt chunks and exhausted budgets. An unobserved lazy or dynamic route is not claimed as cached.

Open one `AssetStore` in an app-private directory. `begin` binds the server and trusted HTTPS mount; `stage` the entry and required dependencies, then `publish`. The fingerprint includes content, effective base and references, response semantics and variant. Only independently verified immutable bytes share content-addressed storage across instances.

Pin each open pane to its generation and restore the lease after restart. `clear` removes current/staging but preserves existing pane pins. `forget_server` also removes the instance's pins and indexes after closing its panes. Neither touches WebView data, cookies, credentials or private messages. `rebuild` preserves the last complete version until commit.

Limits: 1 GiB logical public payload / SQLite file, 400 MiB and 3,000 items per generation, 16 MiB per item, four downloads globally / two per instance. An anonymous spool and transient SQLite rollback journal are not blobs. Usage reports logical bytes and actual SQLite file bytes separately. GC runs on open, maintenance or clear/remove; continue idle slices while `more` is true. It never wakes the device.

`cargo test --locked -p connector-assets` exercises disk recovery locally. Per-platform SW/page/worker ownership, MIME/CSP fidelity and browser warm-cache performance still require device evidence. Until those gates pass, the original WebView remains the only online response source.
