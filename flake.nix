{
  description = "Dev environment for the launcher on NixOS / nix, via direnv `use flake`";

  # Optional: nothing in the build or CI uses this. It only gives nix users the
  # tools and libraries that the README's toolchain notes and the CI `apt-get`
  # list give everyone else. flake.lock pins nixpkgs; `nix flake update` bumps it.
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      # The libraries Tauri's Linux (WebKitGTK) backend links against: the same
      # set CI installs with apt before clippy, test and the bundle build.
      tauriLibs = [
        pkgs.webkitgtk_4_1
        pkgs.gtk3
        pkgs.libsoup_3
        pkgs.glib
        pkgs.cairo
        pkgs.pango
        pkgs.gdk-pixbuf
        pkgs.atk
        pkgs.openssl
        pkgs.librsvg
        pkgs.libayatana-appindicator
        pkgs.xdotool
      ];
    in
    {
      devShells.${system}.default = pkgs.mkShell {
        packages = [
          # rustup, not a nixpkgs rustc: it reads rust-toolchain.toml, so the
          # shell runs the exact pinned toolchain (and its clippy) that CI does.
          pkgs.rustup
          pkgs.gcc
          pkgs.pkg-config
          # Front end: `npm run build`, `npm run tauri ...`.
          pkgs.nodejs
          # `cargo audit` (CI's fourth job) and manifest signing / fixtures.
          pkgs.cargo-audit
          pkgs.minisign
        ]
        ++ tauriLibs;

        # The dev binary loads these at run time (`npm run tauri dev`).
        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath tauriLibs;
      };
    };
}
