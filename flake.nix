{
  description = "MoQ Studio headless GPU mixer and web studio";

  # moq caches shared tools, and our nix-cache workflow publishes the Linux
  # dev shell to Quest.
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
    # Keep the CLI in sync with the swole crate in Cargo.lock.
    swole = {
      url = "github:kixel-ai/swole/swole-v0.4.0";
      inputs.quest.inputs.flake-utils.follows = "flake-utils";
    };
  };

  outputs =
    {
      nixpkgs,
      flake-utils,
      rust-overlay,
      swole,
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
          rust-minimal = pkgs.rust-bin.stable."1.98.1".minimal;
          rust-toolchain = rust-minimal.override {
            # `minimal` rather than `default`, which adds hundreds of MB of
            # offline HTML docs to a closure every CI job downloads.
            extensions = [
              "rustfmt"
              "clippy"
              "rust-src"
              "rust-analyzer"
            ];
          };

          mbxShellHook = ''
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
          '';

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

          linuxShellEnv =
            extraLibs:
            lib.optionalAttrs isLinux {
              LD_LIBRARY_PATH = lib.makeLibraryPath ([ pkgs.vulkan-loader ] ++ extraLibs);
              MESA_LVP_ICD = "${lavapipeIcd}/lvp_icd.json";
              # Without it, stdenv links every binary with an RPATH to
              # `<checkout>/outputs/out/lib`, which never exists, so the same
              # code built in two checkouts differs by its path.
              NIX_NO_SELF_RPATH = "1";
            };

          studioShellHook =
            mbxShellHook
            + lib.optionalString isLinux ''

              # Off NixOS, the host's Mesa cannot load from a Nix binary: its
              # libvulkan_radeon.so wants the host's libdrm and libLLVM, and
              # Fedora's Mesa leaves out the H.264 and H.265 encoders anyway.
              # An AMD or Intel GPU, read from the render nodes, gets the
              # flake's Mesa for Vulkan and VA-API. Keep the host drivers
              # on NixOS and NVIDIA hosts, and respect caller overrides.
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
                fi
                unset icd vendor
              fi
            '';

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
                pkg-config
                cargo-nextest
                cargo-deny

                # The web studio: install, lint, type-check, test, and build
                # (`moq/js/libav/stage.ts` uses `python3` for its build lock).
                bun
                biome
                python3

                # `just check` lints.
                shellcheck
                shfmt
                actionlint
                taplo
                nixfmt
              ]
              ++ lib.optionals isLinux [
                iproute2
                util-linux
              ];

            shellHook = studioShellHook;

            env = linuxShellEnv [ pkgs.libva ];
          };

          smokeShell = pkgs.mkShell {
            # Keep Chromium out of the default Rust and web development shell.
            inputsFrom = [ studioShell ];
            packages = lib.optionals isLinux [ pkgs.playwright-driver.browsers ];
            shellHook = ''
              export PLAYWRIGHT_BROWSERS_PATH="${pkgs.playwright-driver.browsers}"
              export PLAYWRIGHT_VERSION="${pkgs.playwright-driver.version}"
              export PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS=true
            ''
            + studioShellHook;
            env =
              linuxShellEnv [ pkgs.libva ]
              // lib.optionalAttrs isLinux {
                PLAYWRIGHT_BROWSERS_PATH = "${pkgs.playwright-driver.browsers}";
                PLAYWRIGHT_VERSION = pkgs.playwright-driver.version;
                PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS = "true";
                VK_DRIVER_FILES = "${lavapipeIcd}/lvp_icd.json";
              };
          };
        in
        {
          legacyPackages.swole = swole.packages.${system}.default;

          devShells = {
            default = studioShell;
          }
          // lib.optionalAttrs isLinux {
            smoke = smokeShell;
            audit = pkgs.mkShellNoCC {
              packages = [
                rust-minimal
                pkgs.cargo-deny
                pkgs.just
              ];
            };
            render = pkgs.mkShell {
              packages = [
                rust-minimal
                pkgs.cargo-nextest
                pkgs.just
                pkgs.cmake
                pkgs.nasm
                pkgs.pkg-config
                pkgs.vulkan-loader
                lavapipeIcd
              ];
              shellHook = mbxShellHook;
              env = linuxShellEnv [ ];
            };
          };

          formatter = pkgs.nixfmt-tree;
        }
      );
}
