{
  lib,
  stdenv,
  fetchurl,
  autoPatchelfHook,
  makeWrapper,
  alsa-lib,
  dbus,
  libdrm,
  libglvnd,
  libjpeg_turbo,
  libva,
  libx11,
  libxcursor,
  libxi,
  libxkbcommon,
  pipewire,
  vulkan-loader,
  wayland,
}:

stdenv.mkDerivation (finalAttrs: {
  pname = "hasteclip-bin";
  version = "0.10.0";

  src = fetchurl {
    url = "https://github.com/HasteClip/hasteclip/releases/download/v${finalAttrs.version}/HasteClip-linux-x64.tar.gz";
    sha256 = "1dcd24b64c045868f1a47ad59197dc015c8dc09ec6bd6b557abfcf7410827477";
  };

  nativeBuildInputs = [
    autoPatchelfHook
    makeWrapper
  ];

  buildInputs = [
    alsa-lib
    pipewire
    stdenv.cc.cc.lib
  ];

  # Libraries loaded dynamically by HasteClip.
  runtimeDependencies = map lib.getLib [
    dbus
    libglvnd
    libjpeg_turbo
    libxcursor
    libxi
    libxkbcommon
    wayland
  ];

  # Additional runtime libraries for FFmpeg and GPU acceleration.
  appendRunpaths = [
    "/run/opengl-driver/lib"
    "${placeholder "out"}/libexec/hasteclip/lib"
  ]
  ++ map (dependency: "${lib.getLib dependency}/lib") [
    libdrm
    libva
    libx11
    vulkan-loader
  ];

  dontStrip = true;

  installPhase = ''
    runHook preInstall

    appDir="$out/libexec/hasteclip"
    appId=io.github.kaillr.HasteClip

    install -Dm755 hasteclip "$appDir/hasteclip"
    install -m755 ffmpeg ffprobe "$appDir/"
    cp -a lib "$appDir/"

    install -Dm644 ffmpeg-LICENSE.txt \
      "$out/share/licenses/hasteclip/ffmpeg-LICENSE.txt"

    install -Dm644 "$appId.desktop" \
      "$out/share/applications/$appId.desktop"

    install -Dm644 "$appId.png" \
      "$out/share/icons/hicolor/256x256/apps/$appId.png"

    substituteInPlace "$out/share/applications/$appId.desktop" \
      --replace-fail 'Exec=hasteclip' "Exec=$out/bin/hasteclip"

    # Keep FFmpeg beside the executable and expose desktop integration.
    makeWrapper "$appDir/hasteclip" "$out/bin/hasteclip" \
      --set-default XDG_DATA_DIRS /usr/local/share:/usr/share \
      --prefix XDG_DATA_DIRS : "$out/share"

    runHook postInstall
  '';

  preFixup = ''
    addAutoPatchelfSearchPath "$out/libexec/hasteclip/lib"
  '';

  doInstallCheck = true;

  installCheckPhase = ''
    runHook preInstallCheck

    "$out/libexec/hasteclip/ffmpeg" -version > /dev/null
    "$out/libexec/hasteclip/ffprobe" -version > /dev/null

    runHook postInstallCheck
  '';

  meta = {
    description = "A fast, no-nonsense clip recorder and trimmer";
    homepage = "https://hasteclip.com/";
    license = lib.licenses.gpl3Plus;
    mainProgram = "hasteclip";
    platforms = [ "x86_64-linux" ];
    sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
  };
})
