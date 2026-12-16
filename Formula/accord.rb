class Accord < Formula
  desc "Coordinate coding agents across Git repositories"
  homepage "https://github.com/it-is-i-lobster-tail/accord-cli"
  url "https://github.com/it-is-i-lobster-tail/accord-cli/archive/5fd6dea9503db7463921fd80a5f574d49a0ffe00.tar.gz"
  version "0.1.0-alpha.1"
  sha256 "194276a46cf829e892fd36d9e6573a579ff3318d7b2cb9b3cf76934d9f44df78"
  license "MIT"

  depends_on "rust" => :build
  depends_on arch: :arm64
  depends_on :macos

  def install
    system "cargo", "build", "--locked", "--release", "--bins", "-p", "accord", "-p", "accordd"
    libexec.install "target/release/accord", "target/release/accordd"
    bin.install_symlink libexec/"accord", libexec/"accordd"
  end

  test do
    ENV["HOME"] = testpath.to_s
    ENV["ACCORD_HOME"] = (testpath/"accord-home").to_s
    ENV.prepend_path "PATH", bin
    %w[accord accordd].each do |name|
      assert_equal (libexec/name).realpath, (bin/name).realpath
      assert_equal "#{name} #{version.to_s.split("-").first}", shell_output("#{name} --version").strip
    end
    system bin/"accord", "config", "validate"
  end
end
