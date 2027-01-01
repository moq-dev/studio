# [M] Build reproducible Nix OCI container images and GPU smoke check

## Goal

Deliver reproducible Linux OCI container images (`dockerTools.buildLayeredImage`
in `flake.nix`) bundling `moq-studio`, the built `js/studio/dist` web UI
(`--web-dir`), and minimal Vulkan/Mesa runtime libraries — directly delivering
`VISION.md`'s "one `moq-studio` process owns one show locally or in a cloud
container" pillar — validated by an automated Linux Lavapipe container smoke
test and updated deployment docs.

Non-goals: multi-tenant SaaS orchestration, Kubernetes/Helm charts, shipping
proprietary NVIDIA driver blobs inside the image (NVIDIA runtime mounts host
libraries via NVIDIA Container Toolkit), or maintaining a separate drifting
`Dockerfile` toolchain alongside `flake.nix`.

## Plan

Settled 2027-01-01 with the maintainer (`/quest-plan` backlog vision audit):
✅ build reproducible OCI images directly from `flake.nix` using
`dockerTools.buildLayeredImage` (single pinned source of truth for Rust, Bun,
Mesa, and Vulkan loader) with a Linux Lavapipe smoke check (rejected: separate
multi-stage `Dockerfile` duplicating toolchain setup; maintaining both).

Verified current gap on `main`:

- `doc/deployment.md:62` explicitly notes *"(this repository does not publish
  a container image yet)"*.
- `flake.nix` currently exposes only `devShells` and `legacyPackages`, with no
  `packages` derivations for `moq-studio`, `js/studio`, or OCI images.

Implementation steps:

1. **Nix package derivations (`flake.nix`)**:
   - Define clean Linux package outputs for `js/studio` static assets
     (`studio-web`) and `moq-studio` binaries per encoder backend (`openh264`,
     `nvidia`, `vaapi`, `vulkan-video`), respecting the repo's zero-system-codec
     default build boundary (`sh/check-dependencies.sh`).
   - Build layered OCI images via `pkgs.dockerTools.buildLayeredImage` (e.g.
     `packages.${system}.image-openh264`, `image-nvidia`, `image-vaapi`,
     `image-vulkan-video`) containing:
     - `moq-studio` binary and built `js/studio/dist` at a fixed read-only path
       (e.g. `/srv/moq-studio/dist`),
     - `cacert` (for TLS/RTMPS/WHIP/relay verification), `vulkan-loader`, and
       the matching runtime ICD/drivers (`lavapipe` for `openh264` software
       fallback, Mesa/VA-API for `vaapi`/`vulkan-video`, clean host-mount hooks
       for `nvidia`),
     - non-root UID/GID (`65532:65532`), writable `/var/lib/moq-studio` mount
       point for `show.toml`, `destinations.toml`, `.moq-studio/`, and
       recordings,
     - `Entrypoint = [ "/bin/moq-studio", "--web-dir", "/srv/moq-studio/dist" ]`
       and `ExposedPorts = { "8080/tcp" = {}; }`.
2. **Automated Lavapipe OCI smoke check (`justfile` / `.github/workflows/`)**:
   - Add a repeatable check (e.g. `nix build .#image-openh264` + smoke check)
     verifying the image builds cleanly, contains `/srv/moq-studio/dist`, starts
     `moq-studio` under Lavapipe without missing shared libraries, answers
     `GET /api/v1/health` with `200 OK`, and serves `/` (`index.html`) and
     `/join/`.
   - Ensure `nixfmt` and `just _check-tooling` stay green without expanding
     `devShells.default` closure size.
3. **Docs lockstep (`doc/deployment.md`, `README.md`)**:
   - Remove the "(this repository does not publish a container image yet)"
     caveat from `doc/deployment.md:62` and document building/loading/running
     the Nix OCI image with GPU passthrough (`--device /dev/dri` / NVIDIA
     runtime), read-only secrets, and writable show/recordings mounts.

Validation: `just ci` passes and `nix build .#image-openh264` + container smoke
check pass on Linux.

## Related

- [Slim Playwright smoke Nix shell, Pages workflow, and browser smoke harness](/quest/m1/slim-browser-smoke-shell-and-harness.md) - sibling `flake.nix` hygiene
- [Revert brittle CI source-scrapers, timers.rs AST lint, fake contract tests, and swole flake input](/quest/m0/revert-brittle-ci-guards-and-swole-flake.md) - cleans `flake.nix` / `flake.lock` first
