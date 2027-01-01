{
  description = "IOT automation for people who think like programmers";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    nixpkgs-unstable.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay.url = "github:oxalica/rust-overlay";
    crane.url = "github:ipetkov/crane";
    flockenzeit.url = "github:balsoft/flockenzeit";
    devenv.url = "github:cachix/devenv";
  };

  outputs =
    inputs@{
      self,
      nixpkgs,
      nixpkgs-unstable,
      flake-utils,
      rust-overlay,
      crane,
      flockenzeit,
      devenv,
    }:
    flake-utils.lib.eachSystem
      [
        "x86_64-linux"
        "aarch64-linux"
      ]
      (
        system:
        let
          # pkgs_arm = nixpkgs.legacyPackages."aarch64-linux";
          # pkgs = import nixpkgs {
          #   inherit system;
          #   crossSystem = "aarch64-linux";
          #   overlays = [
          #     (import rust-overlay)
          #     (self: super: {
          #       inherit (pkgs_arm)
          #         openssl protobuf fontconfig freetype xorg mesa wayland
          #         libxkbcommon;
          #     })
          #   ];
          # };
          pkgs = inputs.nixpkgs.legacyPackages.${system}.extend (import rust-overlay);
          pkgs-unstable = nixpkgs-unstable.legacyPackages.${system};
          nodejs = pkgs.nodejs;

          wasm-bindgen-cli = (pkgs.buildWasmBindgenCli rec {
            src = pkgs.fetchCrate {
              pname = "wasm-bindgen-cli";
              version = "0.2.132";
              registryDl = "https://static.crates.io/crates";
              hash = "sha256-0pbTFWToqP5jwtI3gB4b22w3nOTHJX79sV8hlV+4Vr4=";
            };
            # src = pkgs.fetchFromGitHub {
            #   owner = "rustwasm";
            #   repo = "wasm-bindgen";
            #   rev = "0.2.106";
            #   sha256sha256-zRawtjxMOdTMX+mZaiNR3YYfTiZJhf9qj7kXSSeMxrc=UWk=";
            # };

            cargoDeps = pkgs.rustPlatform.fetchCargoVendor {
              inherit src;
              inherit (src) pname version;
              hash = "sha256-yvbjaXTk8Mk0ETP4NJAzbS8hJffCgxFDoMsVeE25YH0=";
              # hash = pkgs.lib.fakeHash;
            };
          }).overrideAttrs (old: {
            # wasm-bindgen-cli 0.2.132 enables ureq's rustls backend
            # (aws-lc-rs) by default. nixpkgs' cargo-setup-hook exports
            # AWS_LC_SYS_USE_SYSTEM=1, which makes aws-lc-sys demand a
            # system-installed AWS-LC that this derivation does not
            # provide. Build with upstream's native-tls feature instead,
            # which uses the openssl already in buildWasmBindgenCli's
            # buildInputs.
            cargoBuildFlags = [ "--no-default-features" "--features" "native-tls" ];
          });

          rustPlatform = pkgs.rust-bin.stable.latest.default.override {
            targets = [ "wasm32-unknown-unknown" ];
            extensions = [ "rust-src" ];
          };

          craneLib = (crane.mkLib pkgs).overrideToolchain rustPlatform;

          nodePackages = pkgs.importNpmLock.buildNodeModules {
            inherit nodejs;
            npmRoot = ./robotica-frontend;
          };

          # Expose the npm CLI tools (webpack etc.) on PATH, like buildNpmPackage's $out/bin used to.
          nodePackagesCli =
            pkgs.runCommand "robotica-frontend-cli"
              {
                nativeBuildInputs = [ nodePackages ];
              }
              ''
                mkdir -p $out/bin
                ln -s ${nodePackages}/node_modules/.bin/* $out/bin/
              '';

          build_env = {
            BUILD_DATE = with flockenzeit.lib.splitSecondsSinceEpoch { } self.lastModified; "${F}T${T}${Z}";
            VCS_REF = "${self.rev or "dirty"}";
          };

          # crane's buildDepsOnly replaces each crate's source with a stub
          # that references none of its dependencies, so cargo's
          # unused-dependency lint would warn about every package-specific
          # dependency on every *-deps build. Allow the lint in the stub
          # manifests only; real builds keep the default level.
          dummySrcLintAllow = ''
            find "$out" -name Cargo.toml -type f | while read -r f; do
              if grep -q '^\[package\]' "$f" && ! grep -q '^\[lints' "$f"; then
                # The stub manifests are copied from the store with mode 444.
                chmod u+w "$f"
                printf '\n[lints.cargo]\nunused_dependencies = "allow"\n' >>"$f"
              fi
            done
          '';

          robotica-frontend =
            let
              common = {
                src = ./.;
                pname = "robotica-frontend";
                version = "0.0.0";
                cargoExtraArgs = "-p robotica-frontend";
                nativeBuildInputs = with pkgs; [ pkg-config ];
                buildInputs = with pkgs; [
                  # openssl
                  protobuf
                ];
                CARGO_BUILD_TARGET = "wasm32-unknown-unknown";
                doCheck = false;
              };

              # Build *just* the cargo dependencies, so we can reuse
              # all of that work (e.g. via cachix) when running in CI
              cargoArtifacts = craneLib.buildDepsOnly (
                common // { extraDummyScript = dummySrcLintAllow; }
              );

              # Run clippy (and deny all warnings) on the crate source.
              clippy = craneLib.cargoClippy (
                {
                  inherit cargoArtifacts;
                  cargoClippyExtraArgs = "-- --deny warnings";
                }
                // common
              );

              # Build the actual crate itself.
              pkg = craneLib.buildPackage (
                {
                  inherit cargoArtifacts;
                  doCheck = false;
                }
                // common
                // build_env
              );
            in
            {
              clippy = clippy;
              pkg = pkg;
            };

          robotica-frontend-bindgen = pkgs.stdenv.mkDerivation {
            name = "robotica-frontend-bindgen";
            src = ./robotica-frontend;

            buildPhase = ''
              ${wasm-bindgen-cli}/bin/wasm-bindgen \
                --target bundler \
                --out-dir pkg \
                --omit-default-module-path \
                ${robotica-frontend.pkg}/lib/robotica_frontend.wasm

              ln -s ${nodePackages}/node_modules ./node_modules
              export PATH="${nodejs}/bin:${nodePackages}/node_modules/.bin:$PATH"
              webpack
            '';

            installPhase = ''
              mkdir $out
              cp -rv dist/* $out/
            '';
          };

          robotica-backend =
            let
              common = {
                src = ./.;
                pname = "robotica-backend";
                version = "0.0.0";
                cargoExtraArgs = "-p robotica-backend";
                nativeBuildInputs = with pkgs; [ pkg-config ];
                buildInputs = with pkgs; [
                  openssl
                  protobuf
                ];
                # See https://github.com/ipetkov/crane/issues/414#issuecomment-1860852084
                # for possible work around if this is required in the future.
                # installCargoArtifactsMode = "use-zstd";
              };

              # Build *just* the cargo dependencies, so we can reuse
              # all of that work (e.g. via cachix) when running in CI
              cargoArtifacts = craneLib.buildDepsOnly (
                common // { extraDummyScript = dummySrcLintAllow; }
              );

              # Run clippy (and deny all warnings) on the crate source.
              clippy = craneLib.cargoClippy (
                {
                  inherit cargoArtifacts;
                  cargoClippyExtraArgs = "-- --deny warnings";
                }
                // common
              );

              # Next, we want to run the tests and collect code-coverage, _but only if
              # the clippy checks pass_ so we do not waste any extra cycles.
              coverage = craneLib.cargoTarpaulin ({ cargoArtifacts = clippy; } // common);

              # Build the actual crate itself.
              pkg = craneLib.buildPackage (
                {
                  inherit cargoArtifacts;
                  doCheck = true;
                  # CARGO_LOG = "cargo::core::compiler::fingerprint=info";
                }
                // common
                // build_env
              );
            in
            {
              clippy = clippy;
              coverage = coverage;
              pkg = pkg;
            };

          robotica-freeswitch =
            let
              common = {
                src = ./.;
                pname = "robotica-freeswitch";
                version = "0.0.0";
                cargoExtraArgs = "-p robotica-freeswitch";
                nativeBuildInputs = with pkgs; [ pkg-config ];
                buildInputs = with pkgs; [
                  openssl
                  protobuf
                ];
              };

              # Build *just* the cargo dependencies, so we can reuse
              # all of that work (e.g. via cachix) when running in CI
              cargoArtifacts = craneLib.buildDepsOnly (
                common // { extraDummyScript = dummySrcLintAllow; }
              );

              # Run clippy (and deny all warnings) on the crate source.
              clippy = craneLib.cargoClippy (
                {
                  inherit cargoArtifacts;
                  cargoClippyExtraArgs = "-- --deny warnings";
                }
                // common
              );

              # Next, we want to run the tests and collect code-coverage, _but only if
              # the clippy checks pass_ so we do not waste any extra cycles.
              coverage = craneLib.cargoTarpaulin ({ cargoArtifacts = clippy; } // common);

              # Build the actual crate itself.
              pkg = craneLib.buildPackage (
                {
                  inherit cargoArtifacts;
                  doCheck = true;
                }
                // common
                // build_env
              );
            in
            {
              clippy = clippy;
              coverage = coverage;
              pkg = pkg;
            };

          robotica-slint =
            crossSystem: localSystem:
            let
              pkgs = nixpkgs.legacyPackages.${crossSystem};
              crossPkgs = import nixpkgs {
                inherit crossSystem localSystem;
                overlays = [ (import rust-overlay) ];
              };

              # rustPlatform = crossPkgs.rust-bin.stable.latest.default.override {
              #   targets = [ "wasm32-unknown-unknown" ];
              #   extensions = [ "rust-src" ];
              # };

              # craneLib = (crane.mkLib crossPkgs).overrideToolchain rustPlatform;
              craneLib = (crane.mkLib crossPkgs).overrideToolchain (p: p.rust-bin.stable.latest.default);

              common = {
                src = ./.;
                pname = "robotica-slint";
                version = "0.0.0";
                cargoExtraArgs = "-p robotica-slint";
                nativeBuildInputs = with crossPkgs; [ pkg-config ];
                buildInputs = with pkgs; [
                  openssl
                  protobuf
                  fontconfig
                  freetype
                  libxcb
                  libX11
                  libXcursor
                  libXrandr
                  libXi
                  mesa
                  wayland
                  libxkbcommon
                ];
              };

              # Build *just* the cargo dependencies, so we can reuse
              # all of that work (e.g. via cachix) when running in CI
              cargoArtifacts = craneLib.buildDepsOnly (
                common // { extraDummyScript = dummySrcLintAllow; }
              );

              # Run clippy (and deny all warnings) on the crate source.
              clippy = craneLib.cargoClippy (
                {
                  inherit cargoArtifacts;
                  cargoClippyExtraArgs = "-- --deny warnings";
                }
                // common
              );

              # Next, we want to run the tests and collect code-coverage, _but only if
              # the clippy checks pass_ so we do not waste any extra cycles.
              coverage = craneLib.cargoTarpaulin ({ cargoArtifacts = clippy; } // common);

              libPath = pkgs.lib.makeLibraryPath [
                pkgs.libGL
                pkgs.libxkbcommon
                pkgs.dbus.lib
                pkgs.wayland
                pkgs.fontconfig
              ];

              # Build the actual crate itself.
              pkg = craneLib.buildPackage (
                {
                  inherit cargoArtifacts;
                  doCheck = true;

                  postFixup = pkgs.lib.optional pkgs.stdenv.hostPlatform.isLinux ''
                    rpath=$(patchelf --print-rpath $out/bin/robotica-slint)
                    patchelf --set-rpath "$rpath:${libPath}" $out/bin/robotica-slint
                  '';
                }
                // common
                // build_env
              );
            in
            {
              libPath = libPath;
              clippy = clippy;
              coverage = coverage;
              pkg = pkg;
            };

          # Clippy and test checks for a single host-system crate.
          # extraAttrs override or extend the common crane attributes
          # (e.g. buildInputs or nativeBuildInputs).
          cargoCheck =
            pname: extraAttrs:
            let
              common = {
                inherit pname;
                version = "0.1.0";
                src = ./.;
                cargoExtraArgs = "-p ${pname}";
                nativeBuildInputs = with pkgs; [ pkg-config ];
              } // extraAttrs;

              # Build *just* the cargo dependencies, so we can reuse
              # all of that work (e.g. via cachix) when running in CI
              cargoArtifacts = craneLib.buildDepsOnly (
                common // { extraDummyScript = dummySrcLintAllow; }
              );

              # Run clippy (and deny all warnings) on the crate source.
              clippy = craneLib.cargoClippy (
                {
                  inherit cargoArtifacts;
                  cargoClippyExtraArgs = "-- --deny warnings";
                }
                // common
              );

              # Build the actual crate itself and run its tests.
              pkg = craneLib.buildPackage (
                {
                  inherit cargoArtifacts;
                  doCheck = true;
                }
                // common
                // build_env
              );
            in
            {
              clippy = clippy;
              pkg = pkg;
            };

          # macrotest runs `cargo expand` on the expansion test cases, so
          # cargo-expand must be available at test time.
          robotica-macro = cargoCheck "robotica-macro" {
            nativeBuildInputs = with pkgs; [ cargo-expand ];
          };

          robotica-common = cargoCheck "robotica-common" {
            buildInputs = with pkgs; [ protobuf ];
          };

          robotica-tokio = cargoCheck "robotica-tokio" {
            buildInputs = with pkgs; [ openssl protobuf ];
            # Build with both features so services/http and the scheduling
            # engine are clippy linted and tested here; otherwise they are
            # only compiled as an unlinted dependency of robotica-backend.
            cargoExtraArgs = "-p robotica-tokio --features websockets,scheduler";
            # The tests in src/database/ (the #[sqlx::test] cases and the
            # zones doctests) need a live PostgreSQL database and
            # DATABASE_URL, which is provided by the devenv shell but not
            # by the build sandbox. End-to-end database behaviour is
            # covered by the test_robotica_backend NixOS test.
            cargoTestExtraArgs = "-- --skip database::";
          };

          libPath = pkgs.lib.makeLibraryPath [
            pkgs.libGL
            pkgs.libxkbcommon
            pkgs.dbus.lib
            pkgs.wayland
            pkgs.fontconfig
          ];
          devShell = devenv.lib.mkShell {
            inherit inputs pkgs;
            modules = [
              {
                packages = [
                  pkgs.uv
                  pkgs-unstable.rust-analyzer
                  pkgs.pkg-config
                  pkgs.openssl
                  pkgs.protobuf
                  pkgs.fontconfig
                  pkgs.freetype
                  nodejs
                  pkgs.wasm-pack
                  wasm-bindgen-cli
                  pkgs.slint-lsp
                  pkgs.nil
                  pkgs.nixd
                  rustPlatform
                  pkgs.cargo-expand
                  # https://github.com/NixOS/nixpkgs/issues/156890
                  pkgs.binaryen
                  nodePackagesCli
                  pkgs.gcc
                  pkgs.sqlx-cli
                  pkgs.influxdb2
                  pkgs.mosquitto
                  pkgs.osv-scanner
                ];
                enterShell = ''
                  export ROBOTICA_DEBUG=true
                  export LD_LIBRARY_PATH="${libPath}"
                  export CONFIG_FILE="$PWD/robotica-backend.yaml"
                  export SLINT_CONFIG_FILE="$PWD/robotica-slint.yaml"
                  export STATIC_PATH="robotica-frontend/dist"
                  export DATABASE_URL="postgresql://robotica:your_secure_password_here@localhost/robotica"
                '';
                processes.mqtt = {
                  exec = "${pkgs.mosquitto}/bin/mosquitto -c mosquitto.conf";
                };
                processes.influxdb = {
                  exec = "${pkgs.influxdb2}/bin/influxd";
                };
                services.postgres = {
                  enable = true;
                  package = pkgs.postgresql_15.withPackages (ps: [ ps.postgis ]);
                  listen_addresses = "127.0.0.1";
                  initialDatabases = [ { name = "robotica"; } ];
                  initialScript = ''
                    \c robotica;
                    CREATE USER robotica with encrypted password 'your_secure_password_here';
                    GRANT ALL PRIVILEGES ON DATABASE robotica TO robotica;
                    -- GRANT ALL ON SCHEMA public TO robotica;
                    ALTER USER robotica WITH SUPERUSER;
                  '';
                };
              }
            ];
          };

          test_robotica_backend = pkgs.testers.nixosTest {
            name = "robotica-backend";
            nodes.machine =
              { ... }:
              {
                imports = [
                  self.nixosModules.robotica-backend
                ];
                services.robotica-backend = {
                  enable = true;
                  config = {
                    http = {
                      instance = "test";
                      root_url = "http://localhost:4000/";
                    };
                    logging = {
                      deployment_environment = "prod";
                    };
                    cars = [ ];
                    lights = [ ];
                    strips = [ ];
                    metrics = [ ];
                    presence_trackers = [ ];
                    occupancy_sensors = [ ];
                    night_mode = [ ];
                    water_heaters = [ ];
                    hdmi_matrices = [ ];
                    door_monitors = [ ];
                    open_epaper_link = {
                      url = "http://check.invalid/";
                      timezone = "Australia/Melbourne";
                      displays = [
                        {
                          type = "locations";
                          mac = "0000ABCD00000001";
                          id = "test_car";
                        }
                        {
                          type = "sensors";
                          mac = "0000ABCD00000002";
                          name = "Test Sensors";
                          sensors = [
                            {
                              label = "Temp";
                              topic = "zwave/Test/Environment/49/0/Air_temperature";
                              unit = "°C";
                            }
                            {
                              label = "Humidity";
                              topic = "zwave/Test/Environment/49/0/Humidity";
                            }
                          ];
                        }
                      ];
                    };
                  };

                  secrets = pkgs.writeText "secrets.yaml" ''
                    database_url: "postgresql://robotica:your_secure_password_here@localhost/robotica"
                    mqtt:
                      host: "localhost"
                      port: 1883
                      credentials:
                        type: "UsernamePassword"
                        username: "robotica"
                        password: "pretend_secret"
                    influxdb:
                      url: "http://localhost:8086"
                      token: "token"
                      database: "sensors"
                    http:
                      session_secret: "test_session_secret_test_session_secret"
                      oidc_discovery_url: "https://check.invalid"
                      oidc_client_id: "check"
                      oidc_client_secret: "check"
                      oidc_scopes: "openid"
                  '';
                  debug = false;
                };
                system.stateVersion = "24.05";

                services.postgresql = {
                  enable = true;
                  package = pkgs.postgresql_15;
                  extensions = ps: [ ps.postgis ];
                  initialScript = pkgs.writeText "init.psql" ''
                    CREATE DATABASE robotica;
                    CREATE USER robotica with encrypted password 'your_secure_password_here';
                    ALTER DATABASE robotica OWNER TO robotica;
                    ALTER USER robotica WITH SUPERUSER;
                  '';
                };

                services.mosquitto = {
                  enable = true;
                  # logType = [ "all" ];
                  listeners = [
                    {
                      port = 1883;
                      users.robotica = {
                        password = "pretend_secret";
                        acl = [ "readwrite #" ];
                      };
                    }
                  ];
                };

                services.influxdb2 = {
                  enable = true;
                  provision = {
                    users.passwordFile = pkgs.writeText "influx.txt" "influx_password";
                    organizations.robotica = {
                      buckets.backet = { };
                      auths.robotica = {
                        tokenFile = pkgs.writeText "token.txt" "token";
                        allAccess = true;
                      };
                    };
                  };
                };
              };

            testScript = ''
              machine.wait_for_unit("robotica-backend.service")
              machine.wait_for_open_port(4000)
            '';
          };
        in
        {
          # Disable coverage checks as broken since Rust 1.77:
          # Mar 27 05:16:41.964 ERROR cargo_tarpaulin::test_loader: Error parsing debug information from binary: An I/O error occurred while reading.
          # Mar 27 05:16:41.964  WARN cargo_tarpaulin::test_loader: Stripping symbol information can prevent tarpaulin from working. If you want to do this pass `--engine=llvm`
          # Mar 27 05:16:41.965 ERROR cargo_tarpaulin: Error while parsing binary or DWARF info.
          # Error: "Error while parsing binary or DWARF info."
          checks = {
            robotica-slint-clippy = (robotica-slint system system).clippy;
            # robotica-slint-coverage = (robotica-slint system system).coverage;
            robotica-slint = (robotica-slint system system).pkg;
            robotica-frontend-clippy = robotica-frontend.clippy;
            robotica-frontend = robotica-frontend.pkg;
            robotica-backend-clippy = robotica-backend.clippy;
            # robotica-backend-coverage = robotica-backend.coverage;
            robotica-backend = robotica-backend.pkg;
            robotica-freeswitch-clippy = robotica-freeswitch.clippy;
            # freeswitch-coverage = robotica-freeswitch.coverage;
            robotica-freeswitch = robotica-freeswitch.pkg;
            robotica-macro-clippy = robotica-macro.clippy;
            robotica-macro = robotica-macro.pkg;
            robotica-common-clippy = robotica-common.clippy;
            robotica-common = robotica-common.pkg;
            robotica-tokio-clippy = robotica-tokio.clippy;
            robotica-tokio = robotica-tokio.pkg;
            inherit robotica-frontend-bindgen;
            # TODO check if this works in CI
            inherit test_robotica_backend;
          };

          devShells.default = devShell;
          packages = {
            robotica-frontend = robotica-frontend-bindgen;
            robotica-backend = robotica-backend.pkg;
            robotica-slint = (robotica-slint system system).pkg;
            robotica-slint-aarch64 = (robotica-slint "aarch64-linux" system).pkg;
            robotica-freeswitch = robotica-freeswitch.pkg;
            devenv-up = devShell.config.procfileScript;
          };
        }
      )
    // {
      nixosModules = {
        robotica-backend = import ./modules/robotica-backend.nix { inherit self; };
        robotica-slint = import ./modules/robotica-slint.nix { inherit self; };
        robotica-freeswitch = import ./modules/robotica-freeswitch.nix { inherit self; };
      };
    };
}
