//! Built-in catalogue of well-known caches and artefact directories.
//!
//! Each entry is a *candidate*: we list every path it might live at across
//! Linux / macOS / Windows. The scanner later filters to the ones that
//! actually exist and computes sizes.
//!
//! Adding new entries: keep them honest about risk. When in doubt, bump it up.

use std::path::PathBuf;

use crate::models::{Category, CleanupMethod, RiskLevel, ScanTarget};

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}
fn cache_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(|| home().join(".cache"))
}
fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| home().join(".local/share"))
}
fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| home().join(".config"))
}

fn p(parts: &[&str]) -> PathBuf {
    let mut out = home();
    for part in parts {
        out.push(part);
    }
    out
}

fn delete() -> CleanupMethod {
    CleanupMethod::Delete
}
fn empty() -> CleanupMethod {
    CleanupMethod::EmptyDir
}
fn cmd(prog: &str, args: &[&str], cwd: Option<PathBuf>) -> CleanupMethod {
    CleanupMethod::Command {
        program: prog.to_string(),
        args: args.iter().map(std::string::ToString::to_string).collect(),
        cwd,
    }
}

/// All built-in candidate targets. Many will not exist on a given machine —
/// the scanner filters those out.
#[allow(clippy::vec_init_then_push)] // catalogue is naturally a long push list
#[expect(
    clippy::too_many_lines,
    reason = "the built-in catalogue: one entry per target, data rather than logic"
)]
pub fn builtin() -> Vec<ScanTarget> {
    let mut v = Vec::new();

    // ─────────────────────────── Rust ───────────────────────────
    v.push(ScanTarget::new(
        "rust-cargo-registry-cache",
        "Cargo registry cache",
        Category::Rust,
        RiskLevel::Safe,
        "Compressed crate downloads. Re-fetched on demand. Pure cache.",
        empty(),
        vec![p(&[".cargo", "registry", "cache"])],
    ));
    v.push(ScanTarget::new(
        "rust-cargo-registry-src",
        "Cargo registry sources",
        Category::Rust,
        RiskLevel::Safe,
        "Extracted crate sources. Re-extracted on demand from cache.",
        empty(),
        vec![p(&[".cargo", "registry", "src"])],
    ));
    v.push(ScanTarget::new(
        "rust-cargo-git",
        "Cargo git checkouts",
        Category::Rust,
        RiskLevel::Low,
        "Clones of git dependencies. Re-cloned on demand (network cost).",
        empty(),
        vec![p(&[".cargo", "git", "checkouts"]), p(&[".cargo", "git", "db"])],
    ));
    v.push(ScanTarget::new(
        "rust-sccache",
        "sccache cache",
        Category::Rust,
        RiskLevel::Safe,
        "Shared compilation cache from sccache. Pure cache.",
        empty(),
        vec![p(&[".cache", "sccache"]), p(&[".sccache"])],
    ));
    v.push(ScanTarget::new(
        "rust-rustup-tmp",
        "Rustup downloads/tmp",
        Category::Rust,
        RiskLevel::Safe,
        "Half-finished rustup downloads.",
        empty(),
        vec![p(&[".rustup", "tmp"]), p(&[".rustup", "downloads"])],
    ));

    // ───────────────────────── Flutter / Dart ─────────────────────────
    v.push(ScanTarget::new(
        "dart-pub-cache",
        "Dart pub cache",
        Category::Flutter,
        RiskLevel::Low,
        "Cached pub.dev packages. Re-downloaded on next pub get.",
        delete(),
        vec![p(&[".pub-cache"])],
    ));
    v.push(ScanTarget::new(
        "flutter-engine-cache",
        "Flutter engine artifacts cache",
        Category::Flutter,
        RiskLevel::Low,
        "Downloaded Flutter engine artifacts (per channel / version).",
        delete(),
        vec![
            p(&["flutter", "bin", "cache", "artifacts"]),
            p(&["development", "flutter", "bin", "cache", "artifacts"]),
            p(&["fvm", "versions"]),
        ],
    ));
    v.push(ScanTarget::new(
        "flutter-dart-cache",
        "Dart tool cache",
        Category::Flutter,
        RiskLevel::Safe,
        "Dart analyzer / runner caches.",
        empty(),
        vec![p(&[".dartServer"]), cache_dir().join("dart"), p(&["Library", "Caches", "com.dart.dartlang"])],
    ));

    // ───────────────────────── Node / JS ecosystem ─────────────────────────
    v.push(ScanTarget::new(
        "node-npm-cache",
        "npm cache",
        Category::NodeJs,
        RiskLevel::Safe,
        "npm content-addressable cache (_cacache).",
        empty(),
        vec![p(&[".npm", "_cacache"]), p(&[".npm", "_logs"])],
    ));
    v.push(ScanTarget::new(
        "node-yarn-cache",
        "Yarn cache",
        Category::NodeJs,
        RiskLevel::Safe,
        "Yarn 1.x global cache.",
        empty(),
        vec![p(&[".yarn", "cache"]), p(&[".cache", "yarn"]), p(&["Library", "Caches", "Yarn"])],
    ));
    v.push(ScanTarget::new(
        "node-pnpm-store",
        "pnpm content-addressable store",
        Category::NodeJs,
        RiskLevel::Low,
        "pnpm's global package store. Cleaning forces redownload on next install.",
        delete(),
        vec![p(&[".pnpm-store"]), p(&[".local", "share", "pnpm", "store"])],
    ));
    v.push(ScanTarget::new(
        "node-bun-cache",
        "Bun install cache",
        Category::NodeJs,
        RiskLevel::Safe,
        "Bun's package install cache.",
        empty(),
        vec![p(&[".bun", "install", "cache"])],
    ));
    v.push(ScanTarget::new(
        "node-deno-cache",
        "Deno deps cache",
        Category::NodeJs,
        RiskLevel::Low,
        "Deno's deps & generated dirs.",
        delete(),
        vec![cache_dir().join("deno"), p(&[".deno"]), p(&["Library", "Caches", "deno"])],
    ));
    v.push(ScanTarget::new(
        "node-nvm-cache",
        "nvm Node downloads cache",
        Category::NodeJs,
        RiskLevel::Safe,
        "Cached Node version tarballs.",
        empty(),
        vec![p(&[".nvm", ".cache"])],
    ));
    v.push(ScanTarget::new(
        "node-electron-cache",
        "Electron / electron-builder cache",
        Category::NodeJs,
        RiskLevel::Safe,
        "Electron binaries downloaded by electron-builder.",
        empty(),
        vec![
            cache_dir().join("electron"),
            cache_dir().join("electron-builder"),
            p(&["Library", "Caches", "electron"]),
        ],
    ));
    v.push(ScanTarget::new(
        "node-playwright-cache",
        "Playwright browser binaries",
        Category::NodeJs,
        RiskLevel::Low,
        "Browsers downloaded by Playwright (~300 MB each).",
        delete(),
        vec![cache_dir().join("ms-playwright"), p(&["Library", "Caches", "ms-playwright"])],
    ));
    v.push(ScanTarget::new(
        "node-cypress-cache",
        "Cypress binary cache",
        Category::NodeJs,
        RiskLevel::Low,
        "Cypress test runner binaries.",
        delete(),
        vec![cache_dir().join("Cypress"), p(&["Library", "Caches", "Cypress"])],
    ));
    v.push(ScanTarget::new(
        "node-puppeteer-cache",
        "Puppeteer chromium cache",
        Category::NodeJs,
        RiskLevel::Low,
        "Chromium downloaded by Puppeteer.",
        delete(),
        vec![p(&[".cache", "puppeteer"]), cache_dir().join("puppeteer")],
    ));
    v.push(ScanTarget::new(
        "node-node-gyp-cache",
        "node-gyp cache",
        Category::NodeJs,
        RiskLevel::Safe,
        "Native-module build headers cache.",
        empty(),
        vec![p(&[".node-gyp"])],
    ));

    // ───────────────────────── Python ─────────────────────────
    v.push(ScanTarget::new(
        "py-pip-cache",
        "pip cache",
        Category::Python,
        RiskLevel::Safe,
        "pip wheels & HTTP cache.",
        cmd("pip", &["cache", "purge"], None),
        vec![cache_dir().join("pip"), p(&["Library", "Caches", "pip"])],
    ));
    v.push(ScanTarget::new(
        "py-poetry-cache",
        "Poetry cache",
        Category::Python,
        RiskLevel::Safe,
        "Poetry's package & wheel cache.",
        empty(),
        vec![cache_dir().join("pypoetry"), p(&["Library", "Caches", "pypoetry"])],
    ));
    v.push(ScanTarget::new(
        "py-pdm-cache",
        "PDM cache",
        Category::Python,
        RiskLevel::Safe,
        "PDM package cache.",
        empty(),
        vec![cache_dir().join("pdm")],
    ));
    v.push(ScanTarget::new(
        "py-uv-cache",
        "uv cache",
        Category::Python,
        RiskLevel::Safe,
        "Astral uv's universal Python cache.",
        cmd("uv", &["cache", "clean"], None),
        vec![cache_dir().join("uv"), p(&["Library", "Caches", "uv"])],
    ));
    v.push(ScanTarget::new(
        "py-conda-pkgs",
        "Conda package cache",
        Category::Python,
        RiskLevel::Low,
        "Conda downloaded-package cache (kept across env creates).",
        cmd("conda", &["clean", "-y", "--all"], None),
        vec![p(&["miniconda3", "pkgs"]), p(&["anaconda3", "pkgs"]), p(&[".conda", "pkgs"])],
    ));
    v.push(ScanTarget::new(
        "py-pyenv-cache",
        "pyenv build cache",
        Category::Python,
        RiskLevel::Safe,
        "Source tarballs pyenv downloads to build Pythons.",
        empty(),
        vec![p(&[".pyenv", "cache"])],
    ));
    v.push(ScanTarget::new(
        "py-mypy-cache",
        "mypy caches (home-wide)",
        Category::Python,
        RiskLevel::Safe,
        "mypy incremental caches. Note: project-local .mypy_cache also detected separately.",
        empty(),
        vec![cache_dir().join("mypy")],
    ));

    // ───────────────────────── Go ─────────────────────────
    v.push(ScanTarget::new(
        "go-mod-cache",
        "Go module cache",
        Category::Go,
        RiskLevel::Low,
        "Downloaded Go modules.",
        cmd("go", &["clean", "-modcache"], None),
        vec![p(&["go", "pkg", "mod"])],
    ));
    v.push(ScanTarget::new(
        "go-build-cache",
        "Go build cache",
        Category::Go,
        RiskLevel::Safe,
        "Incremental Go build outputs.",
        cmd("go", &["clean", "-cache"], None),
        vec![cache_dir().join("go-build"), p(&["Library", "Caches", "go-build"])],
    ));

    // ───────────────────────── Java / JVM ─────────────────────────
    v.push(ScanTarget::new(
        "jvm-gradle-caches",
        "Gradle caches",
        Category::Java,
        RiskLevel::Low,
        "Gradle's dependency, wrapper, and daemon caches.",
        empty(),
        vec![p(&[".gradle", "caches"]), p(&[".gradle", "daemon"])],
    ));
    v.push(ScanTarget::new(
        "jvm-maven-repo",
        "Maven local repository",
        Category::Java,
        RiskLevel::Moderate,
        "Local Maven repository (~/.m2/repository). Re-downloaded on demand but can be GB-large.",
        delete(),
        vec![p(&[".m2", "repository"])],
    ));
    v.push(ScanTarget::new(
        "jvm-coursier-cache",
        "Coursier (Scala) cache",
        Category::Java,
        RiskLevel::Safe,
        "Coursier's artifact cache used by sbt/Mill.",
        empty(),
        vec![cache_dir().join("coursier"), p(&["Library", "Caches", "Coursier"])],
    ));
    v.push(ScanTarget::new(
        "jvm-sbt-target",
        "sbt boot/launchers",
        Category::Java,
        RiskLevel::Low,
        "sbt boot directory and launcher cache.",
        empty(),
        vec![p(&[".sbt", "boot"]), p(&[".sbt", "launchers"])],
    ));

    // ───────────────────────── Mobile (iOS / Android) ─────────────────────────
    v.push(ScanTarget::new(
        "ios-xcode-deriveddata",
        "Xcode DerivedData",
        Category::Mobile,
        RiskLevel::Low,
        "Xcode build intermediates (huge). Safe; Xcode rebuilds on next run.",
        delete(),
        vec![p(&["Library", "Developer", "Xcode", "DerivedData"])],
    ));
    v.push(ScanTarget::new(
        "ios-xcode-archives",
        "Xcode Archives",
        Category::Mobile,
        RiskLevel::High,
        "Built archives. CAN contain release builds you may want — review!",
        delete(),
        vec![p(&["Library", "Developer", "Xcode", "Archives"])],
    ));
    v.push(ScanTarget::new(
        "ios-simulator-caches",
        "iOS Simulator caches",
        Category::Mobile,
        RiskLevel::Low,
        "Cached simulator runtime data.",
        empty(),
        vec![
            p(&["Library", "Developer", "CoreSimulator", "Caches"]),
            p(&["Library", "Logs", "CoreSimulator"]),
        ],
    ));
    v.push(ScanTarget::new(
        "ios-device-support",
        "Xcode iOS DeviceSupport",
        Category::Mobile,
        RiskLevel::Moderate,
        "Symbols for connected devices, per-iOS-version. Re-fetched on first connect.",
        delete(),
        vec![p(&["Library", "Developer", "Xcode", "iOS DeviceSupport"])],
    ));
    v.push(ScanTarget::new(
        "android-build-cache",
        "Android Gradle build cache",
        Category::Mobile,
        RiskLevel::Safe,
        "Android Gradle build cache.",
        empty(),
        vec![p(&[".android", "build-cache"]), p(&[".android", "cache"])],
    ));
    v.push(ScanTarget::new(
        "android-avd",
        "Android AVD images",
        Category::Mobile,
        RiskLevel::High,
        "Android Virtual Device disk images. Deleting wipes emulator state!",
        delete(),
        vec![p(&[".android", "avd"])],
    ));

    // ───────────────────────── .NET ─────────────────────────
    v.push(ScanTarget::new(
        "dotnet-nuget",
        "NuGet package cache",
        Category::DotNet,
        RiskLevel::Low,
        "Global NuGet package cache.",
        cmd("dotnet", &["nuget", "locals", "all", "--clear"], None),
        vec![p(&[".nuget", "packages"]), p(&[".local", "share", "NuGet", "v3-cache"])],
    ));
    v.push(ScanTarget::new(
        "dotnet-cache",
        ".NET CLI caches",
        Category::DotNet,
        RiskLevel::Safe,
        "dotnet CLI scratch caches.",
        empty(),
        vec![p(&[".dotnet"])],
    ));

    // ───────────────────────── Ruby ─────────────────────────
    v.push(ScanTarget::new(
        "ruby-gem-cache",
        "RubyGems caches",
        Category::Ruby,
        RiskLevel::Safe,
        "RubyGems-cached .gem files (kept after install).",
        empty(),
        vec![p(&[".gem", "ruby"]), p(&[".gem", "specs"])],
    ));
    v.push(ScanTarget::new(
        "ruby-bundler-cache",
        "Bundler cache",
        Category::Ruby,
        RiskLevel::Safe,
        "Bundler gem cache.",
        empty(),
        vec![p(&[".bundle", "cache"])],
    ));

    // ───────────────────────── C / C++ ─────────────────────────
    v.push(ScanTarget::new(
        "cpp-ccache",
        "ccache",
        Category::Cpp,
        RiskLevel::Safe,
        "ccache compiler cache.",
        cmd("ccache", &["-C"], None),
        vec![cache_dir().join("ccache"), p(&[".ccache"])],
    ));
    v.push(ScanTarget::new(
        "cpp-conan-cache",
        "Conan package cache",
        Category::Cpp,
        RiskLevel::Low,
        "Conan C/C++ package manager cache.",
        empty(),
        vec![p(&[".conan2", "p"]), p(&[".conan", "data"])],
    ));
    v.push(ScanTarget::new(
        "cpp-vcpkg-buildtrees",
        "vcpkg buildtrees",
        Category::Cpp,
        RiskLevel::Low,
        "vcpkg intermediate build trees (not the installed packages).",
        empty(),
        vec![p(&["vcpkg", "buildtrees"]), p(&[".vcpkg", "buildtrees"])],
    ));

    // ───────────────────────── Containers / Docker ─────────────────────────
    v.push(ScanTarget::new(
        "docker-system-prune",
        "Docker dangling images/build cache",
        Category::Container,
        RiskLevel::Low,
        "Runs `docker system prune` to remove unused images, networks & build cache.",
        cmd("docker", &["system", "prune", "-f"], None),
        vec![],
    ));
    v.push(ScanTarget::new(
        "docker-builder-prune",
        "Docker buildx cache",
        Category::Container,
        RiskLevel::Low,
        "Docker buildx build cache (~/.cache for CI builds adds up fast).",
        cmd("docker", &["builder", "prune", "-f"], None),
        vec![],
    ));
    v.push(ScanTarget::new(
        "podman-system-prune",
        "Podman unused resources",
        Category::Container,
        RiskLevel::Low,
        "Runs `podman system prune` if podman is installed.",
        cmd("podman", &["system", "prune", "-f"], None),
        vec![],
    ));

    // ───────────────────────── AI / ML ─────────────────────────
    v.push(ScanTarget::new(
        "ai-huggingface-hub",
        "Hugging Face hub cache",
        Category::AiMl,
        RiskLevel::Moderate,
        "Downloaded HF models, datasets, tokenizers. Often the single biggest dir on disk.",
        delete(),
        vec![p(&[".cache", "huggingface"]), p(&["Library", "Caches", "huggingface"])],
    ));
    v.push(ScanTarget::new(
        "ai-torch-hub",
        "PyTorch hub cache",
        Category::AiMl,
        RiskLevel::Moderate,
        "Models downloaded via torch.hub.",
        delete(),
        vec![p(&[".cache", "torch"]), cache_dir().join("torch")],
    ));
    v.push(ScanTarget::new(
        "ai-ollama-models",
        "Ollama model store",
        Category::AiMl,
        RiskLevel::High,
        "Ollama LLM blobs (gigabytes each). Deleting wipes every pulled model.",
        delete(),
        vec![p(&[".ollama", "models"])],
    ));
    v.push(ScanTarget::new(
        "ai-lmstudio-models",
        "LM Studio model store",
        Category::AiMl,
        RiskLevel::High,
        "LM Studio GGUF downloads (gigabytes each). Deleting wipes every pulled model.",
        delete(),
        vec![p(&[".lmstudio", "models"])],
    ));
    v.push(ScanTarget::new(
        "ai-gpt4all-models",
        "GPT4All model store",
        Category::AiMl,
        RiskLevel::High,
        "GPT4All LLM downloads. Deleting wipes every pulled model.",
        delete(),
        vec![p(&[".cache", "gpt4all"]), p(&["Library", "Application Support", "nomic.ai", "GPT4All"])],
    ));
    v.push(ScanTarget::new(
        "ai-jan-models",
        "Jan model store",
        Category::AiMl,
        RiskLevel::High,
        "Jan (open-source ChatGPT desktop) model downloads.",
        delete(),
        vec![p(&["jan", "models"])],
    ));
    v.push(ScanTarget::new(
        "ai-cortex-models",
        "Cortex.cpp model store",
        Category::AiMl,
        RiskLevel::High,
        "Cortex.cpp (Jan's backend) GGUF downloads.",
        delete(),
        vec![p(&[".cortex", "models"])],
    ));
    v.push(ScanTarget::new(
        "ai-mlx-cache",
        "MLX-LM cache",
        Category::AiMl,
        RiskLevel::Moderate,
        "Apple-Silicon MLX-LM model cache. Redownloads on next run.",
        delete(),
        vec![p(&[".cache", "mlx_lm"]), p(&["Library", "Caches", "mlx_lm"])],
    ));
    v.push(ScanTarget::new(
        "ai-keras",
        "Keras model & dataset cache",
        Category::AiMl,
        RiskLevel::Moderate,
        "Models and datasets downloaded via tf.keras / keras.applications.",
        delete(),
        vec![p(&[".keras"])],
    ));
    v.push(ScanTarget::new(
        "ai-tfhub",
        "TensorFlow Hub cache",
        Category::AiMl,
        RiskLevel::Moderate,
        "Models downloaded via tensorflow_hub.load(). Honours TFHUB_CACHE_DIR if set.",
        delete(),
        vec![p(&[".cache", "tfhub_modules"])],
    ));
    v.push(ScanTarget::new(
        "ai-fastai",
        "fastai cache",
        Category::AiMl,
        RiskLevel::Moderate,
        "Models and datasets downloaded by fastai's untar_data / URLs helpers.",
        delete(),
        vec![p(&[".fastai"])],
    ));
    v.push(ScanTarget::new(
        "ai-mlc-llm",
        "MLC LLM cache",
        Category::AiMl,
        RiskLevel::High,
        "MLC LLM compiled model artefacts (TVM-compiled, GB-scale per model).",
        delete(),
        vec![p(&[".cache", "mlc_llm"]), p(&[".cache", "mlc_chat"])],
    ));
    v.push(ScanTarget::new(
        "ai-llama-cpp",
        "llama.cpp / ggml model dirs",
        Category::AiMl,
        RiskLevel::High,
        "User-managed GGUF/GGML files — often huge, often irreplaceable.",
        delete(),
        vec![p(&[".cache", "llama.cpp"]), p(&["models", "ggml"])],
    ));
    v.push(ScanTarget::new(
        "ai-sentence-transformers",
        "sentence-transformers cache",
        Category::AiMl,
        RiskLevel::Moderate,
        "Cached sentence-transformer models.",
        delete(),
        vec![p(&[".cache", "torch", "sentence_transformers"])],
    ));
    v.push(ScanTarget::new(
        "ai-whisper",
        "OpenAI Whisper models",
        Category::AiMl,
        RiskLevel::Moderate,
        "Whisper transcription model checkpoints.",
        delete(),
        vec![p(&[".cache", "whisper"])],
    ));

    // ───────────────────────── Editors / IDEs ─────────────────────────
    v.push(ScanTarget::new(
        "ed-vscode-cachedextensions",
        "VS Code cached extensions / logs",
        Category::Editor,
        RiskLevel::Low,
        "VS Code transient caches & extension scratch.",
        empty(),
        vec![
            config_dir().join("Code/Cache"),
            config_dir().join("Code/CachedData"),
            config_dir().join("Code/logs"),
            config_dir().join("Code/User/workspaceStorage"),
            p(&["Library", "Application Support", "Code", "Cache"]),
            p(&["Library", "Application Support", "Code", "CachedData"]),
        ],
    ));
    v.push(ScanTarget::new(
        "ed-jetbrains-caches",
        "JetBrains IDE caches",
        Category::Editor,
        RiskLevel::Low,
        "Caches for IntelliJ / PyCharm / GoLand / RustRover / WebStorm etc.",
        empty(),
        vec![
            cache_dir().join("JetBrains"),
            p(&["Library", "Caches", "JetBrains"]),
            p(&[".cache", "JetBrains"]),
        ],
    ));
    v.push(ScanTarget::new(
        "ed-nvim-cache",
        "Neovim caches",
        Category::Editor,
        RiskLevel::Safe,
        "Neovim shada, lsp logs, treesitter cache.",
        empty(),
        vec![cache_dir().join("nvim"), data_dir().join("nvim/site/parser")],
    ));

    // ───────────────────────── Browsers ─────────────────────────
    v.push(ScanTarget::new(
        "br-chrome-cache",
        "Chrome cache",
        Category::Browser,
        RiskLevel::Low,
        "Browser HTTP cache only — bookmarks/history not affected.",
        empty(),
        vec![config_dir().join("google-chrome/Default/Cache"), p(&["Library", "Caches", "Google", "Chrome"])],
    ));
    v.push(ScanTarget::new(
        "br-firefox-cache",
        "Firefox cache",
        Category::Browser,
        RiskLevel::Low,
        "Firefox HTTP / image caches.",
        empty(),
        vec![cache_dir().join("mozilla/firefox"), p(&["Library", "Caches", "Firefox"])],
    ));
    v.push(ScanTarget::new(
        "br-safari-cache",
        "Safari cache (macOS)",
        Category::Browser,
        RiskLevel::Low,
        "Safari's WebKit cache.",
        empty(),
        vec![p(&["Library", "Caches", "com.apple.Safari"])],
    ));
    v.push(ScanTarget::new(
        "br-brave-cache",
        "Brave cache",
        Category::Browser,
        RiskLevel::Low,
        "Brave's HTTP / GPU / code caches. Bookmarks, history, and \
         passwords are stored separately and are not touched.",
        empty(),
        vec![
            config_dir().join("BraveSoftware/Brave-Browser/Default/Cache"),
            config_dir().join("BraveSoftware/Brave-Browser/Default/Code Cache"),
            config_dir().join("BraveSoftware/Brave-Browser/Default/GPUCache"),
            p(&["Library", "Caches", "BraveSoftware", "Brave-Browser", "Default", "Cache"]),
        ],
    ));
    v.push(ScanTarget::new(
        "br-vivaldi-cache",
        "Vivaldi cache",
        Category::Browser,
        RiskLevel::Low,
        "Vivaldi's HTTP / code caches.",
        empty(),
        vec![
            config_dir().join("vivaldi/Default/Cache"),
            config_dir().join("vivaldi/Default/Code Cache"),
            p(&["Library", "Caches", "com.vivaldi.Vivaldi"]),
        ],
    ));
    v.push(ScanTarget::new(
        "br-opera-cache",
        "Opera cache",
        Category::Browser,
        RiskLevel::Low,
        "Opera's HTTP / code caches.",
        empty(),
        vec![
            config_dir().join("opera/Cache"),
            config_dir().join("opera/Code Cache"),
            p(&["Library", "Caches", "com.operasoftware.Opera"]),
        ],
    ));
    v.push(ScanTarget::new(
        "br-arc-cache",
        "Arc browser cache (macOS)",
        Category::Browser,
        RiskLevel::Low,
        "The Browser Company's Arc — Chromium under the hood, same cache shape.",
        empty(),
        vec![
            p(&["Library", "Caches", "company.thebrowser.Browser"]),
            p(&["Library", "Application Support", "Arc", "User Data", "Default", "Cache"]),
        ],
    ));
    v.push(ScanTarget::new(
        "br-tor-cache",
        "Tor Browser cache",
        Category::Browser,
        RiskLevel::Low,
        "Tor Browser's HTTP cache. Hidden-service identity and history \
         live in the profile and are not touched.",
        empty(),
        vec![
            config_dir().join("torbrowser/tbb"),
            p(&[".tor-browser"]),
            p(&["Library", "Application Support", "TorBrowser-Data"]),
        ],
    ));

    // ───────────────────────── System caches / trash ─────────────────────────
    v.push(ScanTarget::new(
        "sys-user-cache",
        "User cache dir misc",
        Category::SystemCache,
        RiskLevel::Low,
        "Catch-all for misc apps under the user cache dir. Inspect before purging.",
        empty(),
        vec![cache_dir()],
    ));
    // Per-user macOS temp dir ($TMPDIR, e.g. /var/folders/xx/.../T).
    // This is *user-private*, on-disk (not tmpfs), and macOS only
    // auto-purges it on a multi-day cadence — so it can hold real
    // cruft. We list it informationally; the cleanup empties it but
    // never removes the dir itself. Listed at Low because nothing
    // user-critical *should* live here, but apps occasionally stash
    // recoverable state across launches.
    if let Some(tmp) = std::env::var_os("TMPDIR").map(PathBuf::from) {
        // Only surface on macOS — the same env var on Linux usually
        // points at `/tmp` (tmpfs, shared, not what we want here).
        if tmp.starts_with("/var/folders/") || tmp.starts_with("/private/var/folders/") {
            v.push(ScanTarget::new(
                "macos-user-tmpdir",
                "macOS user $TMPDIR",
                Category::Trash,
                RiskLevel::Low,
                "macOS per-user temporary dir. Apps stash sandbox \
                 scratch here; the system clears it only every few days.",
                empty(),
                vec![tmp],
            ));
        }
    }
    // /var/tmp on Linux / BSD: persists across reboots (unlike /tmp,
    // which is usually tmpfs). Holds things like aborted apt downloads
    // and editor swap files. Moderate because it's system-wide — other
    // users' files may live here. We use `EmptyDir` so the directory
    // itself stays put.
    let var_tmp = PathBuf::from("/var/tmp");
    if cfg!(unix) {
        v.push(ScanTarget::new(
            "unix-var-tmp",
            "/var/tmp (persistent temp, Unix)",
            Category::Trash,
            RiskLevel::Moderate,
            "System-wide persistent temp dir (Linux/*BSD). Survives \
             reboots; can hoard old package downloads, editor recovery \
             files, etc. Shared across all users — review before \
             cleaning.",
            empty(),
            vec![var_tmp],
        ));
        // /tmp itself is emitted by the runtime discoverer in
        // `tmp_status.rs` — its description depends on whether the
        // mount is tmpfs and how full it currently is, which the
        // static catalogue can't know.
    }

    v.push(ScanTarget::new(
        "sys-trash-linux",
        "Trash (XDG)",
        Category::Trash,
        RiskLevel::High,
        "Files in your trash. Permanent deletion.",
        empty(),
        vec![data_dir().join("Trash/files"), data_dir().join("Trash/info")],
    ));
    v.push(ScanTarget::new(
        "sys-trash-mac",
        "Trash (macOS)",
        Category::Trash,
        RiskLevel::High,
        "Files in ~/.Trash. Permanent deletion.",
        empty(),
        vec![p(&[".Trash"])],
    ));
    v.push(ScanTarget::new(
        "sys-downloads-old",
        "Old Downloads (>180 days)",
        Category::Trash,
        RiskLevel::High,
        "Files and folders in Downloads nobody has opened or changed for 180 days. Never pre-ticked: you review each one.",
        delete(),
        vec![p(&["Downloads"])],
    ));

    // ───────────────────────── Steam / gaming ─────────────────────────
    // Proton compat data (per-game wine prefixes the Linux Steam client
    // creates). Can balloon to tens of GiB per "Windows" game.
    v.push(ScanTarget::new(
        "steam-compatdata",
        "Steam Proton compatdata",
        Category::Other,
        RiskLevel::Moderate,
        "Per-game Proton/Wine prefixes. Cleaning loses in-game saved data \
         for games that store inside the prefix instead of Steam Cloud.",
        delete(),
        vec![
            p(&[".steam", "steam", "steamapps", "compatdata"]),
            p(&[".local", "share", "Steam", "steamapps", "compatdata"]),
            p(&["Library", "Application Support", "Steam", "steamapps", "compatdata"]),
        ],
    ));
    v.push(ScanTarget::new(
        "steam-shadercache",
        "Steam shader cache",
        Category::Other,
        RiskLevel::Safe,
        "Per-game compiled shaders. Regenerated automatically on next launch.",
        delete(),
        vec![
            p(&[".steam", "steam", "steamapps", "shadercache"]),
            p(&[".local", "share", "Steam", "steamapps", "shadercache"]),
        ],
    ));
    v.push(ScanTarget::new(
        "steam-downloading",
        "Steam download cache",
        Category::Other,
        RiskLevel::Safe,
        "Partial/aborted Steam downloads. Re-downloaded on next install.",
        delete(),
        vec![
            p(&[".steam", "steam", "steamapps", "downloading"]),
            p(&[".local", "share", "Steam", "steamapps", "downloading"]),
        ],
    ));

    // ─────────────────── VM snapshots & disks (huge) ───────────────────
    v.push(ScanTarget::new(
        "vbox-vms",
        "VirtualBox VMs (snapshots + disks)",
        Category::Other,
        RiskLevel::Danger,
        "Virtual machine disks. NEVER auto-clean — review per-VM in the \
         VirtualBox UI. Surfaced here so you can see who's eating the disk.",
        delete(),
        vec![p(&["VirtualBox VMs"]), p(&[".VirtualBox"])],
    ));
    v.push(ScanTarget::new(
        "vmware-vms",
        "VMware virtual machines",
        Category::Other,
        RiskLevel::Danger,
        "VMware VM bundles. NEVER auto-clean — open VMware and remove specific snapshots.",
        delete(),
        vec![
            p(&["Virtual Machines"]),
            p(&["Documents", "Virtual Machines"]),
            p(&["Library", "Application Support", "VMware Fusion"]),
        ],
    ));
    v.push(ScanTarget::new(
        "parallels-vms",
        "Parallels Desktop VMs",
        Category::Other,
        RiskLevel::Danger,
        "Parallels VM bundles. NEVER auto-clean — review in Parallels Control Center.",
        delete(),
        vec![p(&["Parallels"])],
    ));

    // ─────────────────────── Wine prefixes ────────────────────────────
    v.push(ScanTarget::new(
        "wine-default",
        "Wine default prefix",
        Category::Other,
        RiskLevel::High,
        "Default Wine prefix (~/.wine). Contains a virtual C: drive — \
         deleting wipes any Windows apps you've installed.",
        delete(),
        vec![p(&[".wine"])],
    ));
    v.push(ScanTarget::new(
        "wine-bottles",
        "Wine bottles / wineprefixes",
        Category::Other,
        RiskLevel::High,
        "Per-app Wine prefixes managed by wine/bottles/lutris/etc. Each \
         contains a virtual C: drive.",
        delete(),
        vec![
            p(&[".local", "share", "wineprefixes"]),
            p(&[".local", "share", "bottles"]),
            p(&[".local", "share", "lutris"]),
        ],
    ));

    // ─────────────────── Cloud-native / Kubernetes ────────────────────
    v.push(ScanTarget::new(
        "helm-cache",
        "Helm cache",
        Category::Container,
        RiskLevel::Safe,
        "Cached Helm charts. Refetched on next `helm install`.",
        empty(),
        vec![cache_dir().join("helm")],
    ));
    v.push(ScanTarget::new(
        "kubectl-cache",
        "kubectl HTTP cache",
        Category::Container,
        RiskLevel::Safe,
        "kubectl's HTTP response cache. Rebuilt on demand.",
        empty(),
        vec![p(&[".kube", "cache"])],
    ));
    v.push(ScanTarget::new(
        "minikube-cache",
        "minikube caches",
        Category::Container,
        RiskLevel::Low,
        "minikube downloaded ISOs and container images.",
        empty(),
        vec![p(&[".minikube", "cache"])],
    ));

    // ─────────────────── macOS Spotlight indexes ─────────────────────
    v.push(ScanTarget::new(
        "macos-spotlight-userlibrary",
        "Spotlight index (user library, macOS)",
        Category::SystemCache,
        RiskLevel::Low,
        "macOS Spotlight search index. Rebuilt automatically; rebuilding \
         takes hours but no data loss.",
        empty(),
        vec![p(&["Library", "Metadata"])],
    ));

    // ─────────────────────── Newer dev caches ─────────────────────────
    v.push(ScanTarget::new(
        "deno-v2-deps",
        "Deno v2 deps + .deno_dir",
        Category::NodeJs,
        RiskLevel::Low,
        "Deno v2 dependency cache.",
        delete(),
        vec![p(&[".deno", "deps"]), p(&[".deno_dir"])],
    ));
    v.push(ScanTarget::new(
        "bun-build-cache",
        "Bun build cache",
        Category::NodeJs,
        RiskLevel::Safe,
        "Bun's build & bundler cache.",
        empty(),
        vec![p(&[".bun", "install", "cache"]), cache_dir().join("bun")],
    ));
    v.push(ScanTarget::new(
        "uv-build-cache",
        "uv (Astral) build cache",
        Category::Python,
        RiskLevel::Safe,
        "uv's wheel + sdist build cache.",
        cmd("uv", &["cache", "clean"], None),
        vec![cache_dir().join("uv"), p(&["Library", "Caches", "uv"])],
    ));
    v.push(ScanTarget::new(
        "go-test-cache",
        "Go test cache",
        Category::Go,
        RiskLevel::Safe,
        "Go's test result cache. Rebuilt on next `go test`.",
        cmd("go", &["clean", "-testcache"], None),
        vec![cache_dir().join("go-build").join("testcache")],
    ));

    // ─────────────────── Misc dev-adjacent ─────────────────────
    v.push(ScanTarget::new(
        "ide-rancher-desktop",
        "Rancher Desktop data",
        Category::Container,
        RiskLevel::Moderate,
        "Rancher Desktop VM disk + container images.",
        empty(),
        vec![p(&[".rd"]), p(&["Library", "Application Support", "rancher-desktop"])],
    ));
    v.push(ScanTarget::new(
        "ide-orbstack-data",
        "OrbStack data",
        Category::Container,
        RiskLevel::Moderate,
        "OrbStack container/VM data (macOS).",
        empty(),
        vec![p(&[".orbstack"])],
    ));

    // ─────────────── Comms apps (Linux + macOS coverage) ───────────────
    // The Windows variants live further down in `windows_targets()`. These
    // entries hit the Linux and macOS install locations for the *same*
    // applications. The scanner filters out paths that don't exist, so it
    // is safe to list every plausible location for each app.
    v.push(ScanTarget::new(
        "comms-slack-cache",
        "Slack cache (Linux/macOS)",
        Category::Browser,
        RiskLevel::Safe,
        "Slack's Electron caches — HTTP, GPU shaders, code cache. Slack \
         rebuilds them on next launch. Sign-in is preserved (it lives in \
         IndexedDB, which we do not touch).",
        empty(),
        vec![
            config_dir().join("Slack/Cache"),
            config_dir().join("Slack/Code Cache"),
            config_dir().join("Slack/GPUCache"),
            p(&["Library", "Application Support", "Slack", "Cache"]),
            p(&["Library", "Application Support", "Slack", "Code Cache"]),
            p(&["Library", "Application Support", "Slack", "GPUCache"]),
        ],
    ));
    v.push(ScanTarget::new(
        "comms-discord-cache",
        "Discord cache (Linux/macOS)",
        Category::Browser,
        RiskLevel::Safe,
        "Discord's Electron HTTP / GPU / code caches. Rebuilt automatically.",
        empty(),
        vec![
            config_dir().join("discord/Cache"),
            config_dir().join("discord/Code Cache"),
            config_dir().join("discord/GPUCache"),
            p(&["Library", "Application Support", "discord", "Cache"]),
            p(&["Library", "Application Support", "discord", "Code Cache"]),
            p(&["Library", "Application Support", "discord", "GPUCache"]),
        ],
    ));
    v.push(ScanTarget::new(
        "comms-teams-cache",
        "Microsoft Teams cache (Linux/macOS)",
        Category::Browser,
        RiskLevel::Safe,
        "Teams Electron cache. Often hundreds of MB; rebuilt on next launch.",
        empty(),
        vec![
            config_dir().join("Microsoft/Microsoft Teams/Cache"),
            config_dir().join("Microsoft/Microsoft Teams/Code Cache"),
            config_dir().join("Microsoft/Microsoft Teams/GPUCache"),
            p(&["Library", "Application Support", "Microsoft", "Teams", "Cache"]),
            p(&["Library", "Application Support", "Microsoft", "Teams", "Code Cache"]),
            // The new Teams ("Teams 2") binary uses a different bundle id.
            p(&["Library", "Containers", "com.microsoft.teams2", "Data", "Library", "Caches"]),
        ],
    ));
    v.push(ScanTarget::new(
        "comms-spotify-cache",
        "Spotify cache (Linux/macOS)",
        Category::Browser,
        RiskLevel::Safe,
        "Spotify's local audio + image cache. Streaming downloads are \
         re-fetched on demand; offline-saved playlists live in a separate \
         folder we leave alone.",
        empty(),
        vec![
            cache_dir().join("spotify"),
            p(&[".cache", "spotify"]),
            p(&["Library", "Caches", "com.spotify.client"]),
        ],
    ));
    v.push(ScanTarget::new(
        "comms-zoom-cache",
        "Zoom cache (Linux/macOS)",
        Category::Browser,
        RiskLevel::Safe,
        "Zoom's local caches and old auto-update installer payloads. \
         Recorded meetings live elsewhere; we never touch those.",
        empty(),
        vec![
            p(&[".zoom", "data"]),
            p(&[".zoom", "logs"]),
            p(&["Library", "Caches", "us.zoom.xos"]),
            p(&["Library", "Application Support", "zoom.us", "AutoUpdater"]),
        ],
    ));
    v.push(ScanTarget::new(
        "comms-whatsapp-cache",
        "WhatsApp Desktop cache",
        Category::Browser,
        RiskLevel::Safe,
        "WhatsApp Desktop's Electron HTTP/code cache. Messages and media \
         live in IndexedDB, which we do not touch.",
        empty(),
        vec![
            config_dir().join("WhatsApp/Cache"),
            config_dir().join("WhatsApp/Code Cache"),
            p(&["Library", "Application Support", "WhatsApp", "Cache"]),
        ],
    ));
    v.push(ScanTarget::new(
        "comms-signal-cache",
        "Signal Desktop cache",
        Category::Browser,
        RiskLevel::Safe,
        "Signal Desktop's Electron caches. Sealed-sender keys and the \
         encrypted message DB live in `sql/` and are not touched.",
        empty(),
        vec![
            config_dir().join("Signal/Cache"),
            config_dir().join("Signal/Code Cache"),
            config_dir().join("Signal/GPUCache"),
            p(&["Library", "Application Support", "Signal", "Cache"]),
            p(&["Library", "Application Support", "Signal", "Code Cache"]),
        ],
    ));

    // ─────────────── Linux package-manager helpers ───────────────
    // System-wide pkg caches (apt/dnf/pacman archives) need root and are
    // surfaced via dedicated `spacebooster doctor` hints rather than here.
    // What we *can* clean from a user session: flatpak unused runtimes,
    // old snap revisions, and nix's per-user GC.
    v.push(ScanTarget::new(
        "linux-flatpak-unused",
        "Flatpak unused runtimes",
        Category::SystemCache,
        RiskLevel::Low,
        "Flatpak runtimes no longer needed by any installed app. \
         `flatpak uninstall --unused` removes them safely.",
        cmd("flatpak", &["uninstall", "--unused", "-y"], None),
        vec![p(&[".local", "share", "flatpak"])],
    ));
    v.push(ScanTarget::new(
        "linux-snap-cache",
        "Snap revision cache",
        Category::SystemCache,
        RiskLevel::Low,
        "Old snap revisions sitting in `~/snap/<app>/<rev>`. Snap keeps \
         the last few so you can roll back. Listed informationally — \
         remove specific revisions with `sudo snap remove <app> --revision=<n>`.",
        empty(),
        vec![p(&["snap"])],
    ));
    v.push(ScanTarget::new(
        "linux-nix-gc",
        "Nix store garbage",
        Category::SystemCache,
        RiskLevel::Low,
        "Dead paths in /nix/store plus older user-profile generations. \
         /nix/store itself is a read-only mount — individual paths can't \
         be `rm`-deleted. The correct freeing path is `nix-collect-garbage -d`, \
         which removes everything older than the current generation. For a \
         single specific path, run `nix-store --delete <path>` after dropping \
         any GC roots referencing it.",
        cmd("nix-collect-garbage", &["-d"], None),
        vec![
            PathBuf::from("/nix/store"),
            PathBuf::from("/nix/var/nix"),
            p(&[".nix-profile"]),
            p(&[".nix-defexpr"]),
        ],
    ));

    // ─────────────── Adobe Creative Cloud media caches ───────────────
    // Premiere / After Effects / Photoshop all share a "Media Cache" dir
    // that holds rendered previews + conformed audio. On a creator's
    // machine these routinely hit double-digit GB. They regenerate from
    // source media on next project open — pure scratch space.
    v.push(ScanTarget::new(
        "adobe-media-cache",
        "Adobe Common Media Cache",
        Category::SystemCache,
        RiskLevel::Safe,
        "Adobe Premiere / After Effects / Audition shared media cache \
         (conformed audio, peak files, rendered previews). Regenerated \
         on next project open — pure scratch.",
        empty(),
        vec![
            p(&["Library", "Application Support", "Adobe", "Common", "Media Cache"]),
            p(&["Library", "Application Support", "Adobe", "Common", "Media Cache Files"]),
            p(&["AppData", "Roaming", "Adobe", "Common", "Media Cache"]),
            p(&["AppData", "Roaming", "Adobe", "Common", "Media Cache Files"]),
        ],
    ));
    v.push(ScanTarget::new(
        "adobe-photoshop-temp",
        "Photoshop scratch / autosave",
        Category::SystemCache,
        RiskLevel::Low,
        "Photoshop's scratch + autosave directory. Only matters if PS is \
         not currently running; live edits are kept on disk while open.",
        empty(),
        vec![p(&["Library", "Application Support", "Adobe", "Adobe Photoshop AutoRecover"])],
    ));
    v.push(ScanTarget::new(
        "adobe-lightroom-camera-raw",
        "Lightroom Camera Raw cache",
        Category::SystemCache,
        RiskLevel::Safe,
        "Adobe Camera Raw cache (decoded raw thumbnails). Lightroom \
         rebuilds entries on demand; large libraries see big savings.",
        empty(),
        vec![
            p(&["Library", "Caches", "Adobe", "CameraRaw", "Cache2"]),
            p(&["AppData", "Local", "Adobe", "CameraRaw", "Cache2"]),
        ],
    ));

    // ─────────────── macOS Xcode / dev extras ───────────────
    v.push(ScanTarget::new(
        "macos-coresimulator-caches",
        "CoreSimulator caches",
        Category::Mobile,
        RiskLevel::Low,
        "macOS CoreSimulator's caches (simulator boot snapshots, dyld \
         shared cache copies). Rebuilt on next simulator launch.",
        empty(),
        vec![p(&["Library", "Caches", "com.apple.CoreSimulator"])],
    ));
    // macOS diagnostic / crash report stores. Persistent across
    // reboots; each report is small but they accumulate over the
    // lifetime of the machine. User-level is safe to empty; the
    // /Library/... system-wide store is also user-readable on most
    // macOS configs but deleting it requires admin — we surface size
    // anyway so the user knows.
    v.push(ScanTarget::new(
        "macos-user-diagnostic-reports",
        "macOS crash reports (user)",
        Category::SystemCache,
        RiskLevel::Safe,
        "Per-user app crash reports. Regenerated on next crash; safe \
         to clear if you've already grabbed what you need from \
         Console.app.",
        empty(),
        vec![p(&["Library", "Logs", "DiagnosticReports"])],
    ));
    v.push(ScanTarget::new(
        "macos-system-diagnostic-reports",
        "macOS crash reports (system)",
        Category::SystemCache,
        RiskLevel::Moderate,
        "System-wide crash reports under /Library/Logs/DiagnosticReports. \
         Deleting may require admin. Information-only listing if not.",
        empty(),
        vec![PathBuf::from("/Library/Logs/DiagnosticReports")],
    ));
    v.push(ScanTarget::new(
        "macos-user-logs",
        "macOS user logs",
        Category::SystemCache,
        RiskLevel::Low,
        "Per-app log directory under ~/Library/Logs. Many apps rotate \
         logs themselves; many do not. Anything not actively held open \
         is safe to clear.",
        empty(),
        vec![p(&["Library", "Logs"])],
    ));
    v.push(ScanTarget::new(
        "macos-temporary-items",
        "macOS Library/Caches/TemporaryItems",
        Category::Trash,
        RiskLevel::Safe,
        "A staging dir used by Apple's frameworks for in-flight \
         downloads and document scratch. Cleared at every login on \
         healthy systems; pure cruft when it isn't.",
        empty(),
        vec![p(&["Library", "Caches", "TemporaryItems"])],
    ));
    v.push(ScanTarget::new(
        "macos-saved-application-state",
        "macOS Saved Application State",
        Category::SystemCache,
        RiskLevel::Low,
        "macOS's \"resume where you left off\" window-state snapshots. \
         Apps will simply open at default size after clearing.",
        empty(),
        vec![p(&["Library", "Saved Application State"])],
    ));

    v.push(ScanTarget::new(
        "macos-quicklook-cache",
        "QuickLook thumbnail cache",
        Category::SystemCache,
        RiskLevel::Safe,
        "macOS QuickLook thumbnail cache. Rebuilt automatically. Safe to \
         empty; many Finder weirdnesses are fixed by clearing it.",
        cmd("qlmanage", &["-r", "cache"], None),
        vec![
            p(&["Library", "Caches", "com.apple.QuickLook.thumbnailcache"]),
            // The system-wide variant under /private/var/folders is owned
            // by the user, so listing it is fine.
        ],
    ));

    // ─────────────── Misc common-utility caches ───────────────
    v.push(ScanTarget::new(
        "util-blender-temp",
        "Blender temp + autosave",
        Category::SystemCache,
        RiskLevel::Low,
        "Blender's per-version temp directory: undo buffers, render \
         autosaves. The directory regenerates per session.",
        empty(),
        vec![p(&[".cache", "blender"]), p(&["Library", "Caches", "Blender"])],
    ));
    v.push(ScanTarget::new(
        "util-audacity-temp",
        "Audacity temporary recordings",
        Category::SystemCache,
        RiskLevel::Moderate,
        "Audacity's working files for unsaved projects. Closing Audacity \
         and clearing this is safe; doing it with the app open will \
         destroy in-progress edits.",
        empty(),
        vec![p(&[".cache", "audacity"]), p(&["Library", "Application Support", "audacity", "SessionData"])],
    ));
    v.push(ScanTarget::new(
        "util-vlc-cache",
        "VLC media cache",
        Category::SystemCache,
        RiskLevel::Safe,
        "VLC's metadata + thumbnail cache. Recently-played history is \
         kept; only the regenerable cache is cleared.",
        empty(),
        vec![cache_dir().join("vlc"), p(&["Library", "Caches", "org.videolan.vlc"])],
    ));
    v.push(ScanTarget::new(
        "util-libreoffice-cache",
        "LibreOffice user backup + extensions cache",
        Category::SystemCache,
        RiskLevel::Low,
        "LibreOffice cached extension installers and backup snapshots. \
         Documents themselves are NOT in here.",
        empty(),
        vec![
            config_dir().join("libreoffice/4/user/backup"),
            config_dir().join("libreoffice/4/cache"),
            p(&["Library", "Application Support", "LibreOffice", "4", "user", "backup"]),
        ],
    ));

    // ───────────────────────── Windows-specific ─────────────────────────
    v.extend(windows_targets());

    v
}

#[cfg(windows)]
fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from)
}
#[cfg(not(windows))]
fn env_path(_var: &str) -> Option<PathBuf> {
    None
}

/// Catalogue entries that only make sense on Windows. On other platforms the
/// `env_path` lookups all return `None`, the paths list ends up empty, and
/// the scanner drops these candidates automatically — so it's safe to keep
/// them in the unified catalogue.
#[expect(
    clippy::too_many_lines,
    reason = "the built-in catalogue: one entry per target, data rather than logic"
)]
fn windows_targets() -> Vec<ScanTarget> {
    let mut v = Vec::new();

    // %TEMP% / %TMP% — per-user temp dir (the big one).
    let user_temp = [env_path("TEMP"), env_path("TMP")].into_iter().flatten().collect::<Vec<_>>();
    if !user_temp.is_empty() {
        v.push(ScanTarget::new(
            "win-user-temp",
            "Windows user TEMP (%TEMP%)",
            Category::SystemCache,
            RiskLevel::Low,
            "Per-user temp directory. Apps drop installers, extracts, and \
             half-finished downloads here. Anything currently in use will be locked \
             by the OS and silently skipped.",
            empty(),
            user_temp,
        ));
    }

    // C:\Windows\Temp — system temp (admin clears typically).
    let win_temp = env_path("SystemRoot")
        .map(|p| p.join("Temp"))
        .into_iter()
        .filter(|p| p.exists() || cfg!(windows))
        .collect::<Vec<_>>();
    if !win_temp.is_empty() {
        v.push(ScanTarget::new(
            "win-system-temp",
            "Windows system Temp (C:\\Windows\\Temp)",
            Category::SystemCache,
            RiskLevel::Moderate,
            "System-wide temp. Some files require admin to remove; in-use files \
             are silently skipped. Safe for an admin to purge between reboots.",
            empty(),
            win_temp,
        ));
    }

    // %LOCALAPPDATA%\Temp (often the real per-user temp).
    if let Some(local) = env_path("LOCALAPPDATA") {
        v.push(ScanTarget::new(
            "win-localappdata-temp",
            "%LOCALAPPDATA%\\Temp",
            Category::SystemCache,
            RiskLevel::Low,
            "Local AppData temp directory used by many installers and apps.",
            empty(),
            vec![local.join("Temp")],
        ));

        // Windows Update download cache (cleared via DISM/Disk Cleanup normally).
        v.push(ScanTarget::new(
            "win-edge-cache",
            "Microsoft Edge cache",
            Category::Browser,
            RiskLevel::Low,
            "Edge HTTP / image / GPU caches.",
            empty(),
            vec![local.join("Microsoft\\Edge\\User Data\\Default\\Cache")],
        ));
        v.push(ScanTarget::new(
            "win-edge-code-cache",
            "Microsoft Edge code cache",
            Category::Browser,
            RiskLevel::Low,
            "Edge V8 / shader cache.",
            empty(),
            vec![local.join("Microsoft\\Edge\\User Data\\Default\\Code Cache")],
        ));
        v.push(ScanTarget::new(
            "win-chrome-cache",
            "Chrome cache (Windows)",
            Category::Browser,
            RiskLevel::Low,
            "Chrome HTTP / image / GPU caches.",
            empty(),
            vec![local.join("Google\\Chrome\\User Data\\Default\\Cache")],
        ));
        v.push(ScanTarget::new(
            "win-firefox-cache",
            "Firefox cache (Windows)",
            Category::Browser,
            RiskLevel::Low,
            "Firefox HTTP / image caches.",
            empty(),
            vec![local.join("Mozilla\\Firefox\\Profiles")],
        ));
        v.push(ScanTarget::new(
            "win-crashdumps",
            "Windows crash dumps",
            Category::SystemCache,
            RiskLevel::Low,
            "Per-app .dmp crash dumps. Can be huge.",
            empty(),
            vec![local.join("CrashDumps")],
        ));
        v.push(ScanTarget::new(
            "win-thumbnail-cache",
            "Explorer thumbnail cache",
            Category::SystemCache,
            RiskLevel::Safe,
            "Thumbnails Explorer rebuilds automatically.",
            empty(),
            vec![local.join("Microsoft\\Windows\\Explorer")],
        ));
        v.push(ScanTarget::new(
            "win-windows-installer-cache",
            "Old delivery optimization files",
            Category::SystemCache,
            RiskLevel::Low,
            "DeliveryOptimization cache (peer-to-peer Windows Update bits).",
            empty(),
            vec![local.join("Packages\\Microsoft.WindowsUpdate*")],
        ));
        // Teams / Slack / Discord chat caches — surprisingly huge.
        v.push(ScanTarget::new(
            "win-teams-cache",
            "Microsoft Teams cache",
            Category::SystemCache,
            RiskLevel::Low,
            "Teams web/blob/code cache.",
            empty(),
            vec![local.join("Microsoft\\Teams\\Cache")],
        ));
        v.push(ScanTarget::new(
            "win-discord-cache",
            "Discord cache",
            Category::SystemCache,
            RiskLevel::Low,
            "Discord HTTP / GPU / code cache.",
            empty(),
            vec![local.join("Discord\\Cache"), local.join("Discord\\Code Cache")],
        ));
        v.push(ScanTarget::new(
            "win-slack-cache",
            "Slack cache (Windows)",
            Category::SystemCache,
            RiskLevel::Low,
            "Slack HTTP / image / code cache.",
            empty(),
            vec![local.join("Slack\\Cache"), local.join("Slack\\Code Cache")],
        ));
        v.push(ScanTarget::new(
            "win-spotify-cache",
            "Spotify Data (audio cache)",
            Category::SystemCache,
            RiskLevel::Low,
            "Spotify offline / streaming cache.",
            empty(),
            vec![local.join("Spotify\\Storage")],
        ));
        v.push(ScanTarget::new(
            "win-visualstudio-cache",
            "Visual Studio component cache",
            Category::Editor,
            RiskLevel::Low,
            "Visual Studio (full) component & MEF cache directories.",
            empty(),
            vec![local.join("Microsoft\\VisualStudio"), local.join("Microsoft\\VSApplicationInsights")],
        ));
        v.push(ScanTarget::new(
            "win-vs-code-cache",
            "VS Code Windows caches",
            Category::Editor,
            RiskLevel::Low,
            "Cache / CachedData / logs / workspaceStorage for VS Code on Windows.",
            empty(),
            vec![
                local.join("Programs\\Microsoft VS Code\\Cache"),
                env_path("APPDATA").unwrap_or_default().join("Code\\Cache"),
                env_path("APPDATA").unwrap_or_default().join("Code\\CachedData"),
                env_path("APPDATA").unwrap_or_default().join("Code\\logs"),
                env_path("APPDATA").unwrap_or_default().join("Code\\User\\workspaceStorage"),
            ],
        ));
        v.push(ScanTarget::new(
            "win-nuget-http-cache",
            "NuGet HTTP cache (Windows)",
            Category::DotNet,
            RiskLevel::Safe,
            "NuGet HTTP cache directory.",
            empty(),
            vec![local.join("NuGet\\v3-cache")],
        ));
        v.push(ScanTarget::new(
            "win-pip-cache",
            "pip cache (Windows)",
            Category::Python,
            RiskLevel::Safe,
            "pip wheels & HTTP cache under LOCALAPPDATA.",
            empty(),
            vec![local.join("pip\\Cache")],
        ));
    }

    // %APPDATA% — Recent items can be huge from large apps.
    if let Some(appdata) = env_path("APPDATA") {
        v.push(ScanTarget::new(
            "win-recent",
            "Windows Recent Items",
            Category::SystemCache,
            RiskLevel::Safe,
            "Recent file shortcuts. Rebuilt by Explorer.",
            empty(),
            vec![appdata.join("Microsoft\\Windows\\Recent")],
        ));
    }

    // %ProgramData% — shared app caches.
    if let Some(pd) = env_path("ProgramData") {
        v.push(ScanTarget::new(
            "win-programdata-package-cache",
            "ProgramData Package Cache",
            Category::SystemCache,
            RiskLevel::High,
            "Cached installer bundles. CAN be needed for repair/uninstall — review carefully.",
            empty(),
            vec![pd.join("Package Cache")],
        ));
    }

    // C:\Windows\SoftwareDistribution\Download — Windows Update payload cache.
    if let Some(sysroot) = env_path("SystemRoot") {
        v.push(ScanTarget::new(
            "win-softwaredistribution",
            "Windows Update payload cache",
            Category::SystemCache,
            RiskLevel::Moderate,
            "C:\\Windows\\SoftwareDistribution\\Download — Windows Update keeps installer \
             payloads here. Generally safe to clear when no update is in progress.",
            empty(),
            vec![sysroot.join("SoftwareDistribution\\Download")],
        ));
        v.push(ScanTarget::new(
            "win-prefetch",
            "Windows Prefetch",
            Category::SystemCache,
            RiskLevel::Moderate,
            "Prefetch entries are regenerated automatically. Clearing causes slightly \
             slower first-launch for apps until rebuilt.",
            empty(),
            vec![sysroot.join("Prefetch")],
        ));
        v.push(ScanTarget::new(
            "win-logs-cbs",
            "Windows CBS logs",
            Category::SystemCache,
            RiskLevel::Moderate,
            "Component-Based Servicing logs. Often grow to many GB.",
            empty(),
            vec![sysroot.join("Logs\\CBS")],
        ));
        // WinSxS deliberately *not* surfaced as a ScanTarget. Two
        // reasons: (1) we never act on it — it's `Danger`-gated
        // even with `--force` because deleting it breaks Windows
        // Update; (2) sizing it walks ~150k+ heavily-hardlinked
        // files that Defender intercepts on every stat, dominating
        // Windows scan time. If the user wants to recover that
        // space they run `Dism.exe /Online /Cleanup-Image
        // /StartComponentCleanup` themselves — spacebooster is the
        // wrong tool for that job.
        v.push(ScanTarget::new(
            "win-defender-history",
            "Windows Defender scan history",
            Category::SystemCache,
            RiskLevel::Low,
            "Defender history database. Defender rebuilds it on next scan.",
            empty(),
            vec![p(&["ProgramData", "Microsoft", "Windows Defender", "Scans", "History"])],
        ));

        // Kernel-mode crash dumps. C:\Windows\Minidump\ collects one
        // .dmp per BSOD; LiveKernelReports holds live-system diagnostics.
        // Both are admin-readable (and admin-writable to delete). Safe
        // once you've already harvested anything useful for debugging.
        v.push(ScanTarget::new(
            "win-minidump",
            "Windows kernel minidumps",
            Category::SystemCache,
            RiskLevel::Moderate,
            "C:\\Windows\\Minidump — one .dmp per blue-screen event. \
             Useful for diagnostics; otherwise pure clutter.",
            empty(),
            vec![sysroot.join("Minidump")],
        ));
        v.push(ScanTarget::new(
            "win-live-kernel-reports",
            "Windows LiveKernelReports",
            Category::SystemCache,
            RiskLevel::Moderate,
            "C:\\Windows\\LiveKernelReports — live-system kernel dumps. \
             Often multi-GB. Admin clears safely once any active \
             diagnostics are exported.",
            empty(),
            vec![sysroot.join("LiveKernelReports")],
        ));
        // Windows Setup / DISM / Windows Update log dirs. These are
        // append-only and never auto-clean. Listed at Low because the
        // contents are pure logs — clearing only affects diagnostics.
        v.push(ScanTarget::new(
            "win-panther-logs",
            "Windows setup logs (Panther)",
            Category::SystemCache,
            RiskLevel::Low,
            "C:\\Windows\\Panther — Windows install / feature-update \
             logs. Not used by the running OS once setup completes.",
            empty(),
            vec![sysroot.join("Panther")],
        ));
        v.push(ScanTarget::new(
            "win-dism-logs",
            "DISM operation logs",
            Category::SystemCache,
            RiskLevel::Low,
            "C:\\Windows\\Logs\\DISM — Deployment Image Servicing logs. \
             Append-only; safe to clear when not running DISM.",
            empty(),
            vec![sysroot.join("Logs").join("DISM")],
        ));
        v.push(ScanTarget::new(
            "win-update-logs",
            "Windows Update logs",
            Category::SystemCache,
            RiskLevel::Low,
            "C:\\Windows\\Logs\\WindowsUpdate — append-only WU logs.",
            empty(),
            vec![sysroot.join("Logs").join("WindowsUpdate")],
        ));
        // IE / legacy Edge / WebCache stores — still present on Win10/11.
        if let Some(local) = env_path("LOCALAPPDATA") {
            v.push(ScanTarget::new(
                "win-inetcache",
                "IE / legacy Edge INetCache",
                Category::Browser,
                RiskLevel::Low,
                "%LOCALAPPDATA%\\Microsoft\\Windows\\INetCache — the old \
                 WinINET cache. Some Win32 apps still write through it.",
                empty(),
                vec![local.join("Microsoft\\Windows\\INetCache")],
            ));
            v.push(ScanTarget::new(
                "win-webcache",
                "Modern WebCache (WebCacheV*.dat)",
                Category::Browser,
                RiskLevel::Moderate,
                "%LOCALAPPDATA%\\Microsoft\\Windows\\WebCache — the ESE \
                 database backing WinINET / Explorer history. Locked \
                 while Explorer or any web-aware Win32 app is running; \
                 clears cleanly otherwise.",
                empty(),
                vec![local.join("Microsoft\\Windows\\WebCache")],
            ));
        }

        // WSL2 distro VHDX images. These grow without ever shrinking on
        // their own — the disk-blocks count inside the guest goes back
        // down, but the VHDX file keeps the reserved space. The
        // remediation is `wsl --shutdown` followed by
        // `diskpart` → `select vdisk` → `compact vdisk`, which a script
        // can't do mid-flight without disrupting the user. We surface
        // the size at Danger so it's *informational* (the picker will
        // refuse to clean Danger items without `--force`, and even with
        // force we don't actually delete the VHDX — see below).
        //
        // The cleanup method is `Delete` *but* we list the paths
        // themselves — which would be catastrophic if anyone confirmed
        // the action. We mitigate by making the description the
        // remediation, by setting risk = Danger (default-skipped), and
        // by recommending the doctor `--reconstruct` path is irrelevant
        // here. If a future iteration wants this to be one-click, the
        // right shape is a `Command` running `wsl --shutdown` plus a
        // staged diskpart script — but that requires admin and is out
        // of scope for now.
        let packages = env_path("LOCALAPPDATA").map(|p| p.join("Packages"));
        if let Some(pkgs) = packages.clone() {
            v.push(ScanTarget::new(
                "win-wsl-vhdx",
                "WSL2 distro disks (VHDX, info-only)",
                Category::SystemCache,
                RiskLevel::Danger,
                "WSL2's ext4.vhdx files grow with use and never shrink. \
                 To reclaim space safely: close all WSL terminals, run \
                 `wsl --shutdown`, then `diskpart` → `select vdisk file=...` → \
                 `compact vdisk`. Listed at Danger so the picker won't \
                 touch these even with --force; deleting them destroys \
                 your Linux home directory.",
                delete(),
                vec![pkgs],
            ));
        }
        // Docker Desktop on Windows uses a VHDX too, in a fixed location.
        if let Some(local) = env_path("LOCALAPPDATA") {
            v.push(ScanTarget::new(
                "win-docker-desktop-vhdx",
                "Docker Desktop disk (VHDX, info-only)",
                Category::Container,
                RiskLevel::Danger,
                "Docker Desktop's wsl-data VHDX. Shrink via Docker \
                 Desktop → Settings → Resources → \"Clean / Purge data\", \
                 or close Docker and `compact vdisk` via diskpart. \
                 Listed at Danger so the picker won't touch it.",
                delete(),
                vec![local.join("Docker").join("wsl").join("data")],
            ));
        }
    }

    v
}

/// User catalogue overlay — entries loaded from `~/.spacebooster/catalogue/*.toml`.
/// Each file is a list of `[[target]]` tables; the schema is intentionally a
/// strict subset of `ScanTarget` so users can't smuggle in surprising cleanup
/// methods. Invalid entries are skipped with a warning to stderr.
///
/// The overlay is *additive*: it never replaces a builtin id. A user file with
/// `id = "rust-cargo-registry-cache"` is silently ignored on collision, so a
/// bad mirror can't shadow well-tested builtins.
pub fn user_overlay() -> Vec<ScanTarget> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let dir = home.join(".spacebooster").join("catalogue");
    let Ok(read) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let builtin_ids: std::collections::HashSet<String> = builtin().iter().map(|t| t.id.clone()).collect();
    let mut seen: std::collections::HashSet<String> = builtin_ids.clone();
    let mut out = Vec::new();
    for entry in read.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("toml") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        match parse_overlay_file(&text) {
            Ok(targets) => {
                for t in targets {
                    if seen.insert(t.id.clone()) {
                        out.push(t);
                    }
                }
            }
            Err(e) => {
                eprintln!("spacebooster: skipping malformed catalogue file {}: {}", path.display(), e);
            }
        }
    }
    out
}

/// Full target catalogue: builtin entries followed by anything in the
/// user overlay directory. Use this in place of `builtin()` from any
/// scan path so the overlay is honoured everywhere.
pub fn all() -> Vec<ScanTarget> {
    let mut v = builtin();
    v.extend(user_overlay());
    v
}

#[derive(serde::Deserialize)]
struct OverlayFile {
    #[serde(default)]
    target: Vec<OverlayTarget>,
}

#[derive(serde::Deserialize)]
struct OverlayTarget {
    id: String,
    name: String,
    category: String,
    risk: String,
    description: String,
    cleanup: String, // "delete" | "empty" | "command:<prog>:<args-comma-sep>"
    paths: Vec<String>,
}

pub fn parse_overlay_file(text: &str) -> Result<Vec<ScanTarget>, String> {
    let file: OverlayFile = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(file.target.len());
    for t in file.target {
        let category =
            parse_category(&t.category).ok_or_else(|| format!("unknown category '{}'", t.category))?;
        let risk = parse_risk(&t.risk).ok_or_else(|| format!("unknown risk '{}'", t.risk))?;
        let cleanup = parse_cleanup(&t.cleanup).ok_or_else(|| format!("unknown cleanup '{}'", t.cleanup))?;
        let paths: Vec<PathBuf> = t.paths.iter().map(|s| expand_overlay_path(s)).collect();
        out.push(ScanTarget::new(t.id, t.name, category, risk, t.description, cleanup, paths));
    }
    Ok(out)
}

fn parse_category(s: &str) -> Option<Category> {
    Some(match s.to_ascii_lowercase().as_str() {
        "rust" => Category::Rust,
        "nodejs" | "node" => Category::NodeJs,
        "python" => Category::Python,
        "go" | "golang" => Category::Go,
        "java" => Category::Java,
        "flutter" => Category::Flutter,
        "dotnet" | ".net" => Category::DotNet,
        "ruby" => Category::Ruby,
        "cpp" | "c++" => Category::Cpp,
        "aiml" | "ai" => Category::AiMl,
        "container" => Category::Container,
        "mobile" => Category::Mobile,
        "editor" => Category::Editor,
        "browser" => Category::Browser,
        "systemcache" | "system" => Category::SystemCache,
        "trash" => Category::Trash,
        "projectbuild" | "build" => Category::ProjectBuild,
        "largefolder" => Category::LargeFolder,
        "toolchain" => Category::Toolchain,
        "other" => Category::Other,
        _ => return None,
    })
}

fn parse_risk(s: &str) -> Option<RiskLevel> {
    Some(match s.to_ascii_lowercase().as_str() {
        "safe" => RiskLevel::Safe,
        "low" => RiskLevel::Low,
        "moderate" => RiskLevel::Moderate,
        "high" => RiskLevel::High,
        "danger" => RiskLevel::Danger,
        _ => return None,
    })
}

fn parse_cleanup(s: &str) -> Option<CleanupMethod> {
    if s.eq_ignore_ascii_case("delete") {
        return Some(CleanupMethod::Delete);
    }
    if s.eq_ignore_ascii_case("empty") {
        return Some(CleanupMethod::EmptyDir);
    }
    if let Some(rest) = s.strip_prefix("command:") {
        let mut parts = rest.splitn(2, ':');
        let prog = parts.next()?.to_string();
        let args = parts.next().map_or_default(|s| s.split(',').map(|t| t.trim().to_string()).collect());
        return Some(CleanupMethod::Command { program: prog, args, cwd: None });
    }
    None
}

/// Expand a few leading-token placeholders so users can write portable
/// paths in their overlay TOML without hardcoding their username.
fn expand_overlay_path(s: &str) -> PathBuf {
    if let Some(rest) = s.strip_prefix("~/") {
        return home().join(rest);
    }
    if let Some(rest) = s.strip_prefix("$HOME/") {
        return home().join(rest);
    }
    if let Some(rest) = s.strip_prefix("$CACHE/") {
        return cache_dir().join(rest);
    }
    if let Some(rest) = s.strip_prefix("$DATA/") {
        return data_dir().join(rest);
    }
    if let Some(rest) = s.strip_prefix("$CONFIG/") {
        return config_dir().join(rest);
    }
    PathBuf::from(s)
}
