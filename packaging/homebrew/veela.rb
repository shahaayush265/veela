cask "veela" do
  version "1.0.0"
  sha256 :no_check

  url "https://github.com/shahaayush265/veela/releases/download/v#{version}/veela-v#{version}-arm64-macos.dmg"
  name "Veela"
  desc "GPU-accelerated Rust media player built on FFmpeg, libplacebo, and GPUI"
  homepage "https://github.com/shahaayush265/veela"

  app "Veela.app"

  postflight do
    system_command "/usr/bin/xattr", args: ["-cr", "#{appdir}/Veela.app"]
  end
end
