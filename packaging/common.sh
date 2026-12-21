# Shared by the packaging scripts: the version, the target triple's arch, and a release build.
# Sourced, not run.
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
version=${VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)}
arch=${ARCH:-$(uname -m)}
# The binary to package: target/release, or target/<TARGET>/release when TARGET is set.
bin_dir=target/${TARGET:+$TARGET/}release

build_release() {
  if [[ -z ${NO_BUILD:-} ]]; then
    cargo build --release --locked -p spacebooster-cli ${TARGET:+--target "$TARGET"}
  fi
}
