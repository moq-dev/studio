{
  description = "kixel.live Studio: a native streaming studio over Media over QUIC";

  # moq caches shared tools, and our nix-cache workflow publishes the Linux
  # dev shells (including CEF) to Quest.
  nixConfig = {
    extra-substituters = [
      "https://nix.moq.dev"
      "https://nix.kixel.quest"
    ];
    extra-trusted-public-keys = [
      "nix.moq.dev-1:BZ0DtCypDFv1ESX3hxuB42yc0vitSA1YHojSmVwB5bk="
      "nix.kixel.quest-2:VxG5pPqlpBKsAoH+pudaBvTehL5DRBbkMtblKZnK8qY="
    ];
    fallback = true;
  };

  inputs = {
    # quest's nixpkgs, so every repository's dev shell gets the same C compiler and mbx
    # shares build scripts, proc-macros, and the crates built on them across repositories.
    nixpkgs.follows = "quest/nixpkgs";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay.follows = "quest/rust-overlay";
    quest = {
      url = "github:kixel-ai/quest";
      inputs.flake-utils.follows = "flake-utils";
    };
  };

  outputs =
    {
      nixpkgs,
      flake-utils,
      rust-overlay,
      ...
    }:
    flake-utils.lib.eachSystem
      [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ]
      (
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ (import rust-overlay) ];
          };
          inherit (pkgs) lib;
          isLinux = pkgs.stdenv.hostPlatform.isLinux;

          # Pinned to the toolchain moq builds with (rust-toolchain.toml says
          # why), so the submodule's crates compile here as they do there.
          rust-toolchain = pkgs.rust-bin.stable."1.98.1".minimal.override {
            # `minimal` rather than `default`, which adds hundreds of MB of
            # offline HTML docs to a closure every CI job downloads.
            extensions = [
              "rustfmt"
              "clippy"
              "rust-src"
              "rust-analyzer"
            ];
          };

          # Libraries the window opens at runtime rather than links: winit
          # dlopens X11, Wayland, and xkbcommon, and wgpu dlopens the Vulkan
          # loader and libva. Outside NixOS a Nix-built binary cannot find the
          # host's.
          runtimeLibs = lib.optionals isLinux (
            with pkgs;
            [
              vulkan-loader
              libva
              libxkbcommon
              wayland
              libx11
              libxcursor
              libxi
              libxrandr
            ]
          );

          # CEF for browser sources (`cef` feature), at the version the `cef`
          # crate in Cargo.lock binds: bump them together. cef-dll-sys builds
          # its wrapper from this instead of downloading CEF, and a dev build
          # loads libcef.so from it. Patched like nixpkgs' cef-binary, whose
          # install step expects GL libraries this release no longer ships.
          cefArchive = {
            x86_64-linux = {
              name = "cef_binary_156.0.15+gcf671c0+chromium-156.0.8078.80_linux64_minimal";
              hash = "sha256-aHP5dbsEcxZoDqGDmYDtW9TDPIzUzkV2HJQhGFZgU4g=";
              sha1 = "09235427222e026a4f34399742df27c5d98a4f8a";
            };
            aarch64-linux = {
              name = "cef_binary_156.0.15+gcf671c0+chromium-156.0.8078.80_linuxarm64_minimal";
              hash = "sha256-gGZjqeyiqPe+GFSAzn53nFhktc3VK9d0iQU72xkz/rg=";
              sha1 = "85602db8e813ad824b45ae54218476aa3d91d561";
            };
          };
          cef = lib.optionalAttrs isLinux (
            let
              archive = cefArchive.${system};
            in
            pkgs.stdenv.mkDerivation {
              pname = "cef";
              version = "156.0.15";
              src = pkgs.fetchurl {
                url = "https://cef-builds.spotifycdn.com/${lib.escapeURL archive.name}.tar.bz2";
                inherit (archive) hash;
              };
              nativeBuildInputs = [ pkgs.autoPatchelfHook ];
              buildInputs = with pkgs; [
                alsa-lib
                at-spi2-atk
                at-spi2-core
                atk
                cairo
                cups
                dbus
                expat
                glib
                gtk3
                libdrm
                libgbm
                libx11
                libxcb
                libxcomposite
                libxdamage
                libxext
                libxfixes
                libxkbcommon
                libxrandr
                libxshmfence
                nspr
                nss
                pango
                stdenv.cc.cc
              ];
              # libEGL, which libcef.so opens at run time rather than links:
              # without it the GPU process cannot start, and pages paint in
              # memory. runtimeDependencies would reach only executables.
              appendRunpaths = [ "${lib.getLib pkgs.libGL}/lib" ];
              dontStrip = true;
              installPhase = ''
                runHook preInstall
                mkdir $out
                cp -r Release/. Resources/. CMakeLists.txt cmake include libcef_dll $out/
                # cef-dll-sys copies every file here beside the binaries, where
                # the studio loads the Vulkan loader first and ANGLE looks for
                # nowhere else. CEF's own finds no NixOS driver; this one does.
                # Copied, since mbx caches nothing that links from a directory
                # with a symlink out of it, which is every crate above CEF, or
                # with over 2 GiB in it, which is libcef.so's debug info on
                # arm64.
                cp -fL ${lib.getLib pkgs.vulkan-loader}/lib/libvulkan.so.1 $out/libvulkan.so.1
                $STRIP --strip-debug $out/libcef.so
                # What cef-dll-sys checks the version against.
                echo '{"type":"minimal","name":"${archive.name}.tar.bz2","sha1":"${archive.sha1}"}' > $out/archive.json
                runHook postInstall
              '';
            }
          );

          # The VA-API drivers the shell offers libva on a non-NixOS AMD or Intel
          # host, beside each other so libva picks the one for each render node:
          # Mesa's radeonsi encodes on AMD, and Intel's iHD on Intel, which Mesa
          # has no VA-API encoder for.
          vaDrivers = pkgs.runCommand "studio-va-drivers" { } ''
            mkdir $out
            ln -s ${pkgs.mesa}/lib/dri/*_drv_video.so $out/
            ${lib.optionalString (
              system == "x86_64-linux"
            ) "ln -s ${pkgs.intel-media-driver}/lib/dri/iHD_drv_video.so $out/"}
          '';

          # The software-render recipes use Lavapipe on every Linux host. Resolve
          # Mesa's architecture-specific ICD once when the shell is evaluated,
          # rather than running a Nix build for every recipe invocation.
          lavapipeIcd =
            if isLinux then
              pkgs.runCommand "studio-lavapipe-icd" { } ''
                mkdir -p $out
                ln -s ${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.${pkgs.stdenv.hostPlatform.parsed.cpu.name}.json $out/lvp_icd.json
              ''
            else
              null;

          # Where the shell's libasound looks for PCM plugins. ALSA's default
          # device is a plugin on any desktop running a sound server, and the
          # shell's alsa-lib only searches its own store path, so without this
          # the default device fails to open. ALSA_PLUGIN_DIR takes one
          # directory, hence the join.
          alsaPlugins = pkgs.symlinkJoin {
            name = "studio-alsa-plugins";
            paths = [
              pkgs.alsa-plugins
              pkgs.pipewire
            ];
          };

          studioShell = pkgs.mkShell {
            packages =
              with pkgs;
              [
                rust-toolchain
                just
                git
                jq
                cmake
                nasm
                # cef-dll-sys builds CEF's C++ wrapper with Ninja.
                ninja
                pkg-config
                # libclang for the bindgen builds (pipewire, VAAPI).
                rustPlatform.bindgenHook
                # packaging/macos/dmg.sh makes a venv with python3. On macOS,
                # /usr/bin/python3 is an xcrun shim that fails under this
                # shell's SDK.
                python3
                cargo-nextest
                cargo-deny
                cargo-sort
                cargo-shear

                # The join page: install, lint, type-check, test, and build.
                bun

                # cwebp: `just shots` PNGs to the lossy WebP UI PRs host.
                libwebp

                # `just check` lints.
                shellcheck
                shfmt
                actionlint
                taplo
                nixfmt
              ]
              ++ lib.optionals isLinux [
                # cpal's alsa-sys links libasound for the `capture` feature.
                alsa-lib
                # moq-video's and moq-audio's `pipewire` features link libpipewire.
                pipewire
                # A real compositor for the window's frame times with no
                # display (`WLR_BACKENDS=headless sway`), and its screenshots.
                # `--control` drives the window there, so no input tool.
                sway
                grim
              ];

            shellHook = ''
              # `nix develop` points TMPDIR at a fresh nix-shell.* dir that it
              # never removes. Drop it and keep the caller's TMPDIR.
              if [[ ''${NIX_BUILD_TOP-} == */nix-shell.* && -d $NIX_BUILD_TOP ]]; then
                rm -rf "$NIX_BUILD_TOP"
                export TMPDIR=''${NIX_BUILD_TOP%/*}
                unset NIX_BUILD_TOP TMP TEMP TEMPDIR
              fi

              # The pinned toolchain shadows the Cargo shim `mbx setup`
              # installs. Put it back in front, as moq's shell does, so a bare
              # `cargo` here reaches the same wrapper it reaches outside.
              status=$(mbx setup --status 2>/dev/null || true)
              shim=$(printf '%s\n' "$status" | sed -n '1s/.*: //p')
              if [ -x "$shim" ]; then
                export PATH="$(dirname "$shim"):$PATH"
                # stdenv's `CC=gcc` and `CXX=g++` would send build scripts past
                # mbx's compiler shims. Unset, they still find the same
                # compilers, as `cc` and `c++`, but through the cache.
                unset CC CXX
              fi

              # Nested shells prepend this shell's store paths again; keep each
              # directory's first entry so PATH stays under the kernel's limit.
              PATH=$(printf '%s' "$PATH" | awk -v RS=: '!seen[$0]++ { printf "%s%s", sep, $0; sep = ":" }')
            ''
            + lib.optionalString isLinux ''

              # Off NixOS, the host's Mesa cannot load from a Nix binary: its
              # libvulkan_radeon.so wants the host's libdrm and libLLVM, and
              # Fedora's Mesa leaves out the H.264 and H.265 encoders anyway.
              # An AMD or Intel GPU, read from the render nodes, gets the
              # flake's Mesa for Vulkan, VA-API, GBM, and EGL (the last two
              # for Sway's renderer) instead. NixOS has /run/opengl-driver,
              # and an NVIDIA host its own driver, so both keep what they
              # have, as does anything the caller already set
              # (`VK_ICD_FILENAMES` and `__EGL_VENDOR_LIBRARY_DIRS` too, which
              # `VK_DRIVER_FILES` and `__EGL_VENDOR_LIBRARY_FILENAMES` would
              # outrank). The Flatpak manifest unsets those that `flatpak run`
              # would pass on, so add any new one there.
              if [ ! -e /run/opengl-driver ] && [ ! -d /sys/module/nvidia ]; then
                icd=
                for vendor in /sys/class/drm/renderD*/device/vendor; do
                  case $(cat "$vendor" 2>/dev/null) in
                    0x1002) icd="$icd ${pkgs.mesa}/share/vulkan/icd.d/radeon_icd.*.json" ;;
                    0x8086) icd="$icd ${pkgs.mesa}/share/vulkan/icd.d/intel_icd.*.json ${pkgs.mesa}/share/vulkan/icd.d/intel_hasvk_icd.*.json" ;;
                  esac
                done
                if [ -n "$icd" ]; then
                  # shellcheck disable=SC2086 # one glob per ICD, joined below
                  icd=$(printf '%s\n' $icd | sort -u | paste -sd:)
                  [ -n "''${VK_ICD_FILENAMES-}" ] || export VK_DRIVER_FILES=''${VK_DRIVER_FILES-$icd}
                  # The host's implicit layers name libraries the Nix loader
                  # cannot open, and log a loader error for each.
                  export VK_IMPLICIT_LAYER_PATH=''${VK_IMPLICIT_LAYER_PATH-${pkgs.mesa}/share/vulkan/implicit_layer.d}
                  export LIBVA_DRIVERS_PATH=''${LIBVA_DRIVERS_PATH-${vaDrivers}}
                  export GBM_BACKENDS_PATH=''${GBM_BACKENDS_PATH-${pkgs.mesa}/lib/gbm}
                  [ -n "''${__EGL_VENDOR_LIBRARY_DIRS-}" ] || export __EGL_VENDOR_LIBRARY_FILENAMES=''${__EGL_VENDOR_LIBRARY_FILENAMES-${pkgs.mesa}/share/glvnd/egl_vendor.d/50_mesa.json}
                fi
                unset icd vendor
              fi
            '';

            env = lib.optionalAttrs isLinux {
              ALSA_PLUGIN_DIR = "${alsaPlugins}/lib/alsa-lib";
              CEF_PATH = "${cef}";
              LD_LIBRARY_PATH = lib.makeLibraryPath runtimeLibs;
              MESA_LVP_ICD = "${lavapipeIcd}/lvp_icd.json";
              # Without it, stdenv links every binary with an RPATH to
              # `<checkout>/outputs/out/lib`, which never exists, so the same
              # code built in two checkouts differs by its path.
              NIX_NO_SELF_RPATH = "1";
            };
          };
        in
        {
          devShells.default = studioShell;
          devShells.no-cef = studioShell.overrideAttrs (prev: {
            env = removeAttrs prev.env [ "CEF_PATH" ];
            # Also clear the value inherited when entering from the default shell.
            shellHook = prev.shellHook + "\nunset CEF_PATH\n";
          });
          devShells.join = pkgs.mkShellNoCC {
            packages = [ pkgs.bun ];
          };

          formatter = pkgs.nixfmt-tree;
        }
      );
}
