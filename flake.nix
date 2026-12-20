{
  description = "Foli, a local-first reference manager for the terminal";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { nixpkgs, ... }:
    {
      packages = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          foli = pkgs.callPackage ./package.nix { };
        in
        {
          inherit foli;
          default = foli;
        }
      );
    };
}
