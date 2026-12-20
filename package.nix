{
  lib,
  rustPlatform,
  makeWrapper,
  pkg-config,
  sqlite,
  poppler-utils,
  xdg-utils,
  wl-clipboard,
  xclip,
}:
let
  manifest = (lib.importTOML ./Cargo.toml).package;
in
rustPlatform.buildRustPackage {
  pname = manifest.name;
  inherit (manifest) version;

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./samples
      ./src
      ./tests
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;

  nativeBuildInputs = [
    makeWrapper
    pkg-config
  ];
  buildInputs = [ sqlite ];
  nativeCheckInputs = [ poppler-utils ];

  # Let the user's PATH take precedence over the bundled helpers.
  postFixup = ''
    wrapProgram "$out/bin/foli" --suffix PATH : ${
      lib.makeBinPath [
        poppler-utils
        xdg-utils
        wl-clipboard
        xclip
      ]
    }
  '';

  meta = {
    inherit (manifest) description;
    homepage = "https://github.com/FernandoChu/Foli";
    mainProgram = "foli";
    platforms = lib.platforms.linux;
  };
}
