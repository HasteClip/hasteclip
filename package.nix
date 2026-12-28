{
  lib,
  rustPlatform,
  pkg-config,
  makeWrapper,
  alsa-lib,
  dbus,
  ffmpeg,
  pipewire,
  libglvnd,
  libjpeg_turbo,
  libx11,
  libxcursor,
  libxi,
  libxkbcommon,
  vulkan-loader,
  wayland,
}:

rustPlatform.buildRustPackage (finalAttrs: {
  pname = "hasteclip";
  version = (lib.importTOML ./Cargo.toml).workspace.package.version;
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./crates
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;

  nativeCheckInputs = [ ffmpeg ];
  nativeBuildInputs = [
    pkg-config
    rustPlatform.bindgenHook
    makeWrapper
  ];
  buildInputs = [
    alsa-lib
    dbus
    ffmpeg
    pipewire
  ];

  # the capture backend and windowing libraries load these at runtime.
  LD_LIBRARY_PATH = lib.makeLibraryPath [
    dbus
    ffmpeg
    libglvnd
    libjpeg_turbo
    libx11
    libxcursor
    libxi
    libxkbcommon
    vulkan-loader
    wayland
  ];

  postInstall = ''
    appId=io.github.kaillr.HasteClip
    install -Dm644 crates/app/assets/$appId.desktop "$out/share/applications/$appId.desktop"
    for icon in crates/app/assets/glyph-icon/[0-9]*.png; do
      size=$(basename "$icon" .png)
      install -Dm644 "$icon" "$out/share/icons/hicolor/''${size}x$size/apps/$appId.png"
    done
    wrapProgram "$out/bin/hasteclip" \
      --prefix PATH : "${lib.makeBinPath [ ffmpeg ]}" \
      --prefix LD_LIBRARY_PATH : "${finalAttrs.LD_LIBRARY_PATH}" \
      --set-default XDG_DATA_DIRS /usr/local/share:/usr/share \
      --prefix XDG_DATA_DIRS : "$out/share"
  '';

  meta = {
    description = "A fast, no-nonsense clip recorder and trimmer";
    homepage = "https://hasteclip.com/";
    license = lib.licenses.gpl3Plus;
    mainProgram = "hasteclip";
    platforms = [ "x86_64-linux" ];
  };
})
