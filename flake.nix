{
  description = "Monarch – a modern, open source central monitoring server for Monit agents";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # Builds the dependencies in their own derivation, so CI caches and hosts
    # reuse them instead of recompiling every crate on each change.
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      self,
      nixpkgs,
      crane,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      circus.consumerBuilds.nixos-config = {
        repository = "pschmitt/nixos-config";
        ref = "main";
        input = "monarch";
        follows = [
          "nixpkgs"
        ];
        packages.aarch64-linux = [
          "monarch"
          "monarchctl"
          "monarch-ping"
        ];
      };

      # Expose both Linux architectures to Circus.
      hydraJobs = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (system: {
        packages = self.packages.${system} or { };
        # The ARM pool has no KVM; run the VM test on x86_64.
        checks = builtins.removeAttrs (self.checks.${system} or { }) (
          nixpkgs.lib.optional (system == "aarch64-linux") "nixos"
        );
      });

      packages = forAllSystems (
        pkgs:
        let
          craneLib = crane.mkLib pkgs;
          web = pkgs.callPackage ./nix/web.nix { };
          monarch = pkgs.callPackage ./nix/package.nix {
            inherit craneLib web;
          };
        in
        {
          monarchctl = pkgs.callPackage ./nix/cli.nix { inherit craneLib; };
          monarch-ping = pkgs.callPackage ./nix/ping.nix { inherit craneLib; };
          inherit monarch web;
          default = monarch;
        }
        // nixpkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux rec {
          # Fully static (musl) binary, used for release assets and the image.
          monarch-static = pkgs.pkgsStatic.callPackage ./nix/package.nix {
            craneLib = crane.mkLib pkgs.pkgsStatic;
            inherit web;
          };
          monarchctl-static = pkgs.pkgsStatic.callPackage ./nix/cli.nix {
            craneLib = crane.mkLib pkgs.pkgsStatic;
          };
          monarch-ping-static = pkgs.pkgsStatic.callPackage ./nix/ping.nix {
            craneLib = crane.mkLib pkgs.pkgsStatic;
          };
          image = pkgs.dockerTools.buildLayeredImage {
            name = "ghcr.io/pschmitt/monarch";
            tag = monarch-static.version;
            contents = [
              pkgs.cacert
              pkgs.openssh
            ];
            extraCommands = "mkdir -p data tmp && chmod 1777 tmp";
            config = {
              Entrypoint = [ "${monarch-static}/bin/monarch" ];
              Env = [
                "MONARCH_LISTEN=0.0.0.0:8080"
                "MONARCH_DATABASE=/data/monarch.db"
                "SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
              ];
              ExposedPorts."8080/tcp" = { };
              Volumes."/data" = { };
            };
          };
        }
      );

      overlays.default = final: _prev: {
        monarch = final.callPackage ./nix/package.nix {
          craneLib = crane.mkLib final;
        };
        monarchctl = final.callPackage ./nix/cli.nix {
          craneLib = crane.mkLib final;
        };
        monarch-ping = final.callPackage ./nix/ping.nix {
          craneLib = crane.mkLib final;
        };
      };

      nixosModules.default = {
        imports = [ ./nix/module.nix ];
        nixpkgs.overlays = [ self.overlays.default ];
      };

      # The command line client; not part of nixosModules.default.
      nixosModules.monarchctl = {
        imports = [ ./nix/cli-module.nix ];
        nixpkgs.overlays = [ self.overlays.default ];
      };

      checks = forAllSystems (
        pkgs:
        {
          inherit (self.packages.${pkgs.stdenv.hostPlatform.system}) monarch monarchctl monarch-ping;
        }
        // nixpkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          nixos = pkgs.testers.runNixOSTest (import ./nix/test.nix { inherit self; });
          # A system with `services.monarch.rules`: evaluates the module and runs
          # `monarch check-rules` on the generated file.
          module-rules =
            let
              system = nixpkgs.lib.nixosSystem {
                inherit (pkgs.stdenv.hostPlatform) system;
                modules = [
                  self.nixosModules.default
                  {
                    services.monarch = {
                      enable = true;
                      rules = [
                        "set policy open"
                        ''
                          check host gk4
                            policy whitelist
                            expect service "restic backup status"
                        ''
                        ''
                          check checkin "restic backup" on gk4
                            every 2 days grace 1 day
                            with token file "/run/credentials/monarch.service/gk4-restic"
                            if body matches "repo locked" then alert
                        ''
                      ];
                      rulesCredentials.gk4-restic = "/run/secrets/gk4-restic";
                    };
                    boot.loader.grub.enable = false;
                    fileSystems."/" = {
                      device = "none";
                      fsType = "tmpfs";
                    };
                    system.stateVersion = "25.11";
                  }
                ];
              };
              unit = system.config.systemd.services.monarch;
              rules = system.config.environment.etc."monarch/rules".source;
            in
            assert unit.serviceConfig.ExecReload != null;
            assert builtins.elem "gk4-restic:/run/secrets/gk4-restic" unit.serviceConfig.LoadCredential;
            pkgs.runCommand "monarch-module-rules" { } ''
              grep -q 'check host gk4' ${rules}
              grep -q 'with token file' ${rules}
              touch $out
            '';
        }
      );

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            clippy
            rust-analyzer
            rustc
            rustfmt
            nodejs
            sqlite
            monit
            nixfmt
            statix
            deadnix
          ];
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt-tree);
    };
}
