# 1. Publish the registry on GitHub Pages from its own repository

Date: 2026-12-25. Status: accepted.

## Decision

The registry is published at `https://backmatter.github.io/registry`, and that
address is built into pqty.

- The **sources** stay in this repository under `registry/`, where they are
  reviewed together with the code that reads them.
- The **published files** live on the `published` branch of
  [backmatter/registry](https://github.com/backmatter/registry). A workflow
  there builds `main` of this repository every day, tests a changed snapshot
  with every paper, signs the index, and deploys the branch with GitHub Pages.

`PQTY_REGISTRY` replaces the address, for example with a mirror inside an
organisation. A mirror is a copy of the files and needs no key of its own.

## Reasons

- The registry is a directory of static files, so a web server is all it
  needs. GitHub Pages costs nothing, is served by a CDN, and sends
  `Access-Control-Allow-Origin: *`, which browser clients need.
- `github.io` belongs to the organisation for as long as its name does. If the
  registry later gets a domain of its own, GitHub redirects the old address.
- The published history only grows. In this repository it would become part of
  every clone.
- The signing key is a secret of the publishing repository. No workflow that
  runs for a pull request to this repository can read it.

## Alternatives

- **The backmatter server.** It would make every new project depend on one
  machine that also runs other services.
- **GitHub Releases.** Files in a release have no directories, which the format
  and mirrors need.
- **A bucket with a CDN.** It works as well but costs money.

## Consequences

- When GitHub Pages is unavailable, new packages cannot be chosen. Projects
  with a lock continue to work, from the cache or from the original download
  locations.
- GitHub Pages limits a site to 1 GB. A snapshot takes about 1.4 MB, and the
  histories and mirrored files 28 MB at the start. Snapshots are published only when
  something changed.
- TeX Live packages still come from one host, texlive.info. This decision does
  not change that.
