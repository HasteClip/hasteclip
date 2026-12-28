{
  description = "HasteClip clip recorder and editor";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};

      hasteclip = pkgs.callPackage ./package.nix { };
      hasteclip-bin = pkgs.callPackage ./package-bin.nix { };
    in
    {
      packages.${system} = {
        inherit hasteclip hasteclip-bin;
        default = hasteclip-bin;
      };

      devShells.${system}.default = pkgs.mkShell {
        inputsFrom = [ hasteclip ];

        packages = with pkgs; [
          cargo
          rustc
          rustfmt
          clippy
          ffmpeg
        ];

        inherit (hasteclip) LD_LIBRARY_PATH;
      };
    };
}
