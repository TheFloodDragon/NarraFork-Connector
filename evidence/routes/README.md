# A/B route inventories

These are source-review inventories, **not device or release results**. From the repository root:

```sh
python -B tools/release/routes.py check
python -B -m unittest discover -s tools/release -p test_routes.py
python -B tools/release/routes.py diff --inventory-dir <proposed-inventory-directory>
```

`check` and `diff` need only the public connector checkout. The tests build their own temporary bare Git repository. All three inventory commands accept `--instance A` or `--instance B`; omitting it checks both. A diff lists missing, added and changed reviewed IDs; unknown input strings are never echoed. Any byte difference, unknown classification, missing source or invalid lock is blocking (nonzero exit).

Only a maintainer already authorized to read the two local source commits should use `rebuild`. No network, checkout, install, build or source execution is needed:

```sh
python -B tools/release/routes.py rebuild --repo ../NarraFork
python -B tools/release/routes.py rebuild --repo ../NarraFork --export-dir <existing-empty-directory>
```

`rebuild` uses `git ls-tree` and `git show` at the two fixed commits. It never pulls a private repository, writes its index or moves a ref. Optional export creates new files only, does not approve them, and never overwrites a lock. Unknown vocabulary or syntax produces a reason/count instead of copying an unknown path, parameter name/value or source text. Do not automatically update the independent pins on a diff.

| Sample | Commit | Inventory SHA-256 | Page templates | Dock panels | Host checks | Action checks |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| A | `96e14b5012f28b4fcfa3cb0fb49a11a8b0634471` | `8724bfd383c341c62fcc5b765a3b9d3ef52d03b595173f6dca799416ff36eb50` | 84 | 16 | 12 | 36 |
| B | `5927a82cd14af1e97b393e51c07a059bd3ac6dba` | `80c11589680d231f432e2fa89d3f5458723e65e14e069bdf971046071d463bed` | 91 | 18 | 13 | 36 |

Pass the two **whole-file SHA-256** values to the release evidence CLI via separate `--inventory A=<sha256>` and `--inventory B=<sha256>` arguments. Do not substitute a commit ID or `entry_fingerprint`. The latter hashes the Git entry metadata for the reviewed router, panel and host sources; it is not a fingerprint of served HTML, a WebView build, an installed artifact or a live session.

`r-` IDs denote normalized addresses (a layout and its index can share one; `:param` has no value). `p-` IDs denote individually enumerated dock panels. `h-` and `a-` are independent host and end-to-end obligations, not permissions or capability claims. For example, navigating to a terminal page does not exercise its binary stream or resize; opening a file list does not test ticket consumption, upload or Blob cancellation. All records have `observed: unmeasured`. `uncertainties: []` means the fixed local scanner encountered no unclassified syntax in its scoped inputs, **not** that it discovered every runtime plugin or tested any role. The release verifier still requires live inventory discovery and separate actual results per sample, role and target device; unknown/missing entries block release.
