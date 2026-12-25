# 2. Sign the registry index with one online and one offline key

Date: 2026-12-25. Status: accepted.

## Threats

Checksums protect everything below `registry.json`: the index names each
snapshot by digest, and a snapshot names every release and download by digest.
What is left is the index itself:

1. somebody who controls the host, a mirror, or a proxy serves a changed index;
2. they serve an old, genuine index, to hide a fix or a withdrawal;
3. a key is lost or stolen.

A malicious or broken package that a maintainer accepted is outside this
decision. Review and explicit selection guard against that.

## Decision

`registry.json` is wrapped in a `pqty.registry-signed/v1` document with an
Ed25519 signature over its exact text. pqty accepts it when one of two built-in
public keys signed it.

| Key | Kept in | Used for |
| --- | --- | --- |
| active | the Actions secret of backmatter/registry | every publication |
| recovery | the maintainer's keyring, with an encrypted off-site backup | replacing the active key |

**Freshness.** An index is valid for 60 days and is signed again every week. pqty
refuses to choose packages from an expired one. It also remembers the newest
index it has seen and never goes back to an older one, and it refuses an index
that gives a published snapshot another digest.

**What does not need the index.** A lock records the digest of the snapshot, of
each selected release, and of every download. Locked projects therefore install
without a signature and after it expired. `--offline` uses the cached index
whatever its age, because the user asked for it. A cached index is verified
again whenever it is read.

**Local directories** are not checked. Whoever can change them can change pqty.

**Other registries** name their key with `--registry-key` or `key` in
`pqty.toml`.

## Replacing a key

1. Create a key: `pqty registry key --output FILE`. It prints the public half.
2. Release pqty with the new public key in place of the old one in
   `src/registry/trust.rs`.
3. Store the new key as the `PQTY_REGISTRY_SIGNING_KEY` secret.

Between a lost or stolen active key and step 3, the maintainer signs with the
recovery key: read it into `PQTY_REGISTRY_SIGNING_KEY` with `secret-tool lookup
service pqty-registry key recovery`, and run `pqty registry sign DIR` on the
`published` branch. Older versions of pqty accept both keys, so they continue to
work with an index that the recovery key signed. After a theft, they also accept
the thief's until they are updated; there is no revocation list. A replaced
recovery key works the same way.

## Alternatives

- **HTTPS only**, as in the first version. It does not cover the host, mirrors,
  or stale copies.
- **[The Update Framework](https://theupdateframework.io/).** Its separate
  roles answer more key compromises and allow several publishers. There is one
  publisher now, and four kinds of metadata would protect the same few bytes.
  The format can move there: `requires` stops old clients.
- **Sigstore.** Verification needs a much larger dependency and network access
  to certificates or a cached trust root.
- **minisign files next to the index.** A CDN can serve a new index with an old
  signature. One document cannot be torn apart.
