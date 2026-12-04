# Arthur GPT

> **A 100% offline, privacy-first PC assistant built in Rust.**  
> Powered by local LLMs via Ollama, on-device Whisper speech-to-text, and strict native sandboxing. No cloud APIs, no subscriptions, no tracking, and no blind shell execution.

[![CI](https://github.com/Arthur-911/arthur_gpt/actions/workflows/ci.yml/badge.svg)](https://github.com/Arthur-911/arthur_gpt/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/rust-2021_edition-orange.svg)](https://www.rust-lang.org)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Offline](https://img.shields.io/badge/offline-100%25-green.svg)](#overview)
[![Ollama](https://img.shields.io/badge/Ollama-local_llm-purple.svg)](https://ollama.com)

---

## Overview

Arthur GPT is a desktop assistant that runs entirely on your local machine. It combines local LLM reasoning with native Rust safety guarantees:

- **Offline-First:** All language processing and voice transcription run locally. No audio, queries, or files ever leave your PC.
- **Controlled Execution:** The language model cannot run arbitrary shell commands. It only invokes strictly typed Rust tools through structured function calling.
- **Filesystem Isolation:** Path traversal (`..`) is blocked, symlinks are not followed for folder calculations, and file access is strictly restricted to user-whitelisted directories.
- **Safety Confirmations:** Destructive actions (`move_file`, `delete_file`, `open_app`) require explicit console confirmation (`[y/N]`) before anything is touched. Deleted files are routed to the system Recycle Bin rather than permanently removed.

---

## System Requirements

Arthur GPT is designed to be lightweight, running efficiently on modest consumer hardware.

### Hardware Requirements

| Component | Minimum Requirements | Recommended Specifications |
| :--- | :--- | :--- |
| **Operating System** | Windows 10/11 (64-bit), Linux, or macOS | Windows 11 (64-bit) |
| **Processor (CPU)** | 4-core x86_64 or ARM64 processor | 6-core / 12-thread modern CPU or better |
| **Memory (RAM)** | 8 GB total system RAM | 16 GB DDR4/DDR5 RAM |
| **Graphics (GPU)** | Not strictly required (Ollama supports CPU inference) | NVIDIA GPU with 4 GB+ VRAM (e.g., GTX 1650, RTX 3050+) for low-latency responses |
| **Storage** | 5 GB available SSD storage | 10 GB SSD storage |
| **Audio** | Working microphone input (for Push-to-Talk voice mode) | Dedicated headset or clear built-in microphone array |

### Storage Breakdown
* **Ollama Runtime & Model (`qwen2.5:3b`):** ~1.9 GB
* **Whisper Speech-to-Text Model (`ggml-base.en.bin`):** ~148 MB
* **Arthur GPT Core Binary & SQLite Database:** ~50 MB

### Software Requirements
* **Rust Toolchain:** Stable 2021 edition (`rustc` and `cargo` 1.75+)
* **Ollama:** Local LLM runner installed from [ollama.com](https://ollama.com)
* **C++ Compiler (for compiling from source):**
  * Windows: Visual Studio 2022 C++ Build Tools (MSVC), CMake, and LLVM/libclang (portable copies can be configured via `.cargo/config.toml`)
  * Linux: `build-essential`, `cmake`, `libclang-dev`, `alsa-lib`
  * macOS: Xcode command-line tools

---

## Why Arthur GPT Exists

Most AI desktop assistants fall into one of two categories:
1. **Cloud-dependent and invasive:** They transmit your private files, voice clips, and queries to external servers.
2. **Unsafe autonomous agents:** Many open-source desktop agents give an LLM unchecked terminal access, leaving your filesystem vulnerable to hallucinations or unintended commands.

Arthur GPT addresses both issues by treating the LLM strictly as a tool selector rather than a direct executor. When a request comes in, the model generates a structured schema call. The Rust runtime then verifies paths against an explicit whitelist, requests manual confirmation for any state-modifying action, runs the native system call, and returns the result to the model to produce a plain English summary.

---

## Features

### 1. Local Voice (Wake-Word, VAD, Push-to-Talk, TTS) and Terminal Interface
- **Hybrid Input:** Interact via interactive terminal prompt, Push-to-Talk (`/voice`), or hands-free Wake-Word listening (`/listen`).
- **Neural Voice Activity Detection (VAD):** Uses the pure-Rust `earshot` RNN detector to wait silently for human speech, capture with a pre-roll buffer, and stop automatically after trailing silence.
- **On-Device Wake-Word + Whisper STT:** Captures microphone audio via `cpal`, resamples to 16 kHz mono, detects wake phrases (e.g., `"Hey Arthur"`), and transcribes commands locally using `whisper-rs`.
- **On-Device Piper TTS:** Synthesizes spoken responses offline via a local `piper.exe` subprocess with ONNX voices and streams audio through `cpal`.
- **Command Controls:** Type `/talk` (1x mic), `/voice` (Push-to-Talk toggle), `/listen` (always-listening wake-word mode), or `/speak` (toggle spoken responses).

### 2. Built-in System and Filesystem Tools
- **Subfolder Storage Analyzer (`folder_sizes`):** Recursively calculates folder sizes, skips symlinks and unreadable paths, and outputs a sorted list from largest to smallest.
- **File Search (`find_files`):** Searches directories by filename substrings, file extensions, or minimum file sizes.
- **File Reader (`read_text_file`):** Reads text files with safety limits (up to 32 KB) to prevent context window overflow.
- **Local Vector Memory and RAG (`index_notes`, `search_notes`, `remember_fact`):** Incrementally indexes text, Markdown, and code files into SQLite, generates local vector embeddings via Ollama (`nomic-embed-text`), and retrieves relevant passages via hybrid cosine similarity (with automatic lexical fallback).
- **System Telemetry (`disk_usage`, `list_processes`, `battery_status`):** Queries total and available disk capacity, top memory/CPU processes, and battery charging state/health.
- **Proactive System Watchers (`watchers.rs`):** Background daemon monitors battery drain (`<= 20%`), low disk space (`< 10 GB`), and completed browser downloads (ignoring partial `.crdownload`/`.part`/`.tmp` files) with hysteresis deduplication.

### 3. Safety Guardrails
- **Path Sandboxing:** Access is strictly bounded by `allowed_roots` defined in `config.toml`. Attempts to access unauthorized paths or escape via `..` are blocked before execution.
- **Confirmation Prompts:** Modifying tools (`open_app`, `move_file`, `delete_file`) pause execution and require typing `y` or `yes`.
- **Non-Destructive Deletion:** Files are sent to the system Recycle Bin via the `trash` crate; permanent filesystem removal is disabled.
- **SQLite Audit Log:** Turn history and tool invocations are logged locally to `arthur_memory.db`.

---

## Architecture

```
 User (Voice or Text)
          |
          v
   [ CliInputSource ] ---> (Microphone -> cpal -> earshot VAD -> Whisper STT + Wake-Word)
          |
          v
   [ Arthur Brain ] -----> Ollama HTTP API (/api/chat with tool schemas)
          |
          +--> Model requests a tool (e.g. folder_sizes, disk_usage)
          |
          v
   [ Sandbox & Permissions Guard ]
          |  |-- Is canonical path within allowed roots?
          |  \-- Does action require manual confirmation?
          |
          v
   [ Native Rust Tool Execution ] (Sysinfo / Walkdir / Trash / Open)
          |
          v
   [ Brain summaries output ] -> OutputSink (Terminal printout + optional Piper TTS audio)
```

The workspace is organized into three crates:
* **`core` (Library):** The orchestrator (`brain.rs`), Ollama client (`llm.rs`), native tool implementations (`tools/`), sandbox checker (`sandbox.rs`), permission traits (`permissions.rs`), SQLite logger (`memory.rs`), local RAG vector store (`rag.rs`), Whisper STT (`voice.rs`), neural VAD & wake-word matcher (`vad.rs`), Piper TTS (`tts.rs`), and proactive system watchers (`watchers.rs`).
* **`cli` (Binary):** Terminal runner with command history, Push-to-Talk, hands-free wake-word loop, and spoken output.
* **`tray` (Binary):** Background Windows system tray daemon with `Ctrl+Shift+Space` global hotkey, wake-word standby toggle, proactive system alerts, and native OS confirmation dialogs.

---

## Quickstart

### Download Prebuilt Release (Windows x64)
1. Download `arthur_gpt-windows-x86_64.zip` from the [GitHub Releases](https://github.com/Arthur-911/arthur_gpt/releases) page and extract it.
2. Ensure [Ollama](https://ollama.com) is installed and pull the models (`ollama pull qwen2.5:3b` and `ollama pull nomic-embed-text`).
3. Edit `config.toml` to set your `allowed_roots` and voice model paths, then run `run_arthur.bat` or `run_arthur_tray.bat`.

### Build from Source

### 1. Install Prerequisites
Ensure Rust and Ollama are installed:
```bash
rustc --version
cargo --version
ollama --version
```

Pull the default 3B model (and optionally the local embedding model for vector RAG):
```bash
ollama pull qwen2.5:3b
ollama pull nomic-embed-text
ollama serve
```

### 2. Download Whisper Model (for Voice Mode)
Download a 16 kHz GGML Whisper model (e.g., `ggml-base.en.bin`, ~148 MB) and place it on your machine.

### 3. Clone and Configure
```bash
git clone https://github.com/Arthur-911/arthur_gpt.git
cd arthur_gpt
```

Review or edit `config.toml`:
```toml
model = "qwen2.5:3b"
embed_model = "nomic-embed-text"
ollama_url = "http://127.0.0.1:11434"

# Folders Arthur is permitted to read or touch:
allowed_roots = [
    "C:\\arthur_antigravity_shi",
    "C:\\Users\\your_username\\Documents",
    "C:\\Users\\your_username\\Downloads"
]

max_tool_output_bytes = 4096
db_path = "arthur_memory.db"
whisper_model_path = "C:\\arthur_antigravity_shi\\ai\\voice\\whisper\\ggml-base.en.bin"
voice_language = "en"
piper_exe_path = "C:\\arthur_antigravity_shi\\ai\\voice\\piper\\piper\\piper.exe"
piper_model_path = "C:\\arthur_antigravity_shi\\ai\\voice\\piper\\en_US-lessac-medium.onnx"
wake_words = ["hey arthur", "ok arthur", "arthur", "hey author"]
vad_threshold = 0.55
vad_silence_ms = 900
watcher_enabled = true
watcher_interval_secs = 30
watcher_battery_threshold = 20.0
watcher_disk_min_gb = 10
```

### 4. Run Arthur GPT
```bash
# Desktop GUI (Chat history, Voice PTT + TTS, live tool status, audit log, settings)
cargo run -p gui

# Interactive CLI (type commands; /talk, /voice, /listen, /speak available anytime)
cargo run -p cli

# Enable spoken responses while typing
cargo run -p cli -- --speak

# Full two-way Push-to-Talk mode (Whisper STT + Piper TTS)
cargo run -p cli -- --voice

# Hands-free Wake-Word + VAD mode (say "Hey Arthur..." + Piper TTS)
cargo run -p cli -- --listen

# Background System Tray Daemon (Ctrl+Shift+Space global hotkey)
cargo run -p tray
```
On Windows, you can launch the terminal assistant using `run_arthur.bat` or the background tray daemon using `run_arthur_tray.bat`.

---

## Demo Video & Screenshots

> **Ready for Media Capture:** Use the [45-Second Demo Script](docs/demo_script.md) (OBS or Windows Game Bar `Win+Alt+R`) and save screenshots under [docs/screenshots/](docs/screenshots/README.md), then embed them below.

| View | Expected Asset | Description |
| :--- | :--- | :--- |
| **Desktop GUI — Chat & Voice** | `docs/screenshots/gui_chat.png` | Persistent chat history, Voice PTT / TTS controls, and live tool status sidebar |
| **Confirmation Safety Modal** | `docs/screenshots/gui_confirmation.png` | In-app Approve/Deny dialog before `open_app`, `move_file`, or `delete_file` runs |
| **Tools & Audit Trail** | `docs/screenshots/gui_tools_audit.png` | Loaded built-in + plugin tools and SQLite `audit_log` decisions |
| **Settings Panel** | `docs/screenshots/gui_settings.png` | Visual editor for `config.toml` (`model`, `allowed_roots`, `plugins_dir`, voice paths) |
| **Walkthrough Demo Video** | *(Embed `.mp4` / `.gif` via GitHub)* | 45s end-to-end voice query, tool execution, RAG citation, and confirmation flow |

---

## Example Queries

* **Storage Analysis:**
  * *"How much space is each folder in my Documents directory using?"*
  * *"Check my C: drive and tell me how much storage is free."*
* **Locating and Inspecting Files:**
  * *"Find all PDF files in my Downloads folder."*
  * *"Show me the first few lines of my notes.txt file."*
* **System Monitoring:**
  * *"What processes are taking up the most memory right now?"*
  * *"Is my laptop running on battery or AC power, and what is the battery percentage?"*
* **Knowledge & Memory (RAG):**
  * *"Index all my notes in C:\Users\your_username\Documents"*
  * *"Remember that my backup server port is 8443."*
  * *"Search my notes for backup server settings."*
* **File Operations (Triggers confirmation prompt):**
  * *"Open notepad"*
  * *"Move report.pdf to the archive folder"*
  * *"Delete test_file.tmp from my workspace"* (safely moved to Recycle Bin)

---

## Feature Status

| Subsystem | Status | Crate / Module | Automated Tests |
| :--- | :--- | :--- | :--- |
| **Core Tool Engine & Ollama Client** | Implemented & Verified | [brain.rs](core/src/brain.rs), [llm.rs](core/src/llm.rs) | 5 tests (`brain::tests`) |
| **Desktop GUI (`eframe` / `egui`)** | Implemented & Verified | [gui/src/main.rs](gui/src/main.rs) | 1 test (`gui::tests`) |
| **Interactive CLI & Push-to-Talk** | Implemented & Verified | [cli/src/main.rs](cli/src/main.rs) | Compiles & links in CI |
| **Background System Tray & Hotkey** | Implemented & Verified | [tray/src/main.rs](tray/src/main.rs) | 1 test (`tray::tests`) |
| **Offline STT, Neural VAD & Wake-Word** | Implemented & Verified | [voice.rs](core/src/voice.rs), [vad.rs](core/src/vad.rs) | 7 tests (`voice` + `vad`) |
| **Offline Piper TTS Playback** | Implemented & Verified | [tts.rs](core/src/tts.rs) | 3 tests (`tts::tests`) |
| **Structured RAG, Metadata Filter & Citations** | Implemented & Verified | [rag.rs](core/src/rag.rs), [knowledge.rs](core/src/tools/knowledge.rs) | 7 tests (`rag` + `knowledge`) |
| **Agent Evaluation Harness** | Implemented & Verified | [eval.rs](core/src/eval.rs) | 1 test (`eval::tests`) |
| **External Plugin Architecture (`plugin.json`)** | Implemented & Verified | [plugins.rs](core/src/plugins.rs) | 2 tests (`plugins::tests`) |
| **Path Sandbox, Actions & Audit Trail** | Implemented & Verified | [sandbox.rs](core/src/sandbox.rs), [actions.rs](core/src/tools/actions.rs), [memory.rs](core/src/memory.rs) | 10 tests (`sandbox` + `actions`) |
| **System Telemetry & Proactive Watchers** | Implemented & Verified | [system.rs](core/src/tools/system.rs), [watchers.rs](core/src/watchers.rs), [files.rs](core/src/tools/files.rs) | 7 tests (`system` + `watchers` + `files`) |
| **GitHub Actions CI & Release Packaging** | Configured | [.github/workflows/ci.yml](.github/workflows/ci.yml), [.github/workflows/release.yml](.github/workflows/release.yml) | Runs on push / tag |

---

## Supported Model Comparisons

Arthur GPT works with any Ollama model supporting function/tool calling, plus a dedicated local embedding model for RAG:

| Model | Role | Approx. Size | Min RAM / VRAM | Tool-Calling Reliability | Speed | Best For |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **`qwen2.5:3b`** *(default)* | Chat & Tools | ~1.9 GB | 8 GB RAM (CPU) or 4 GB VRAM | Good for single-step tools | Fast | Everyday offline assistant on laptops/mid-range PCs |
| **`qwen2.5:7b`** | Chat & Tools | ~4.7 GB | 16 GB RAM or 6–8 GB VRAM | High (strong multi-step & citations) | Medium | Complex queries, stricter grounding, fewer misformatted tool calls |
| **`llama3.2:3b`** | Chat & Tools | ~2.0 GB | 8 GB RAM or 4 GB VRAM | Moderate | Fast | Lightweight general chat + basic tool calls |
| **`llama3.1:8b`** | Chat & Tools | ~4.9 GB | 16 GB RAM or 8 GB VRAM | High | Medium | Detailed reasoning and multi-tool workflows |
| **`nomic-embed-text`** *(default)* | RAG Embeddings | ~274 MB | Minimal (runs alongside chat model) | N/A (vector embeddings) | Very Fast | Semantic search across indexed Markdown, text, and code files |

> To switch models, update `model` or `embed_model` in `config.toml` (or in the GUI **Settings** tab) after running `ollama pull <model>`.

---

## Installation Troubleshooting

| Symptom / Error | Likely Cause | Fix |
| :--- | :--- | :--- |
| `error: linker 'link.exe' not found` | Compiling outside a Visual Studio C++ environment | Run inside **x64 Native Tools Command Prompt for VS 2022** or initialize `"C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat"` before `cargo build` / `cargo test`. |
| `whisper-rs-sys`: `Unable to find libclang` or `cmake` | Portable CMake/LLVM paths in `.cargo/config.toml` don't match your machine | Install CMake + LLVM (`libclang.dll`) and update `CMAKE` and `LIBCLANG_PATH` in [.cargo/config.toml](.cargo/config.toml) or set them as environment variables. |
| `Model '...' was not found in Ollama (HTTP 404)` or `corrupt manifests detected` | Model not pulled, or `OLLAMA_MODELS` points to a different directory than expected | Set `$env:OLLAMA_MODELS` to your models folder (e.g. `C:\arthur_antigravity_shi\ai\models`), start `ollama serve`, and run `ollama pull qwen2.5:3b` and `ollama pull nomic-embed-text`. |
| `HTTP 400: Direct IP access is not allowed` | System `HTTP_PROXY` intercepting `127.0.0.1` | Loopback URLs bypass proxies automatically in `OllamaClient::new`; for custom setups, unset `HTTP_PROXY` or add `127.0.0.1,localhost` to `NO_PROXY`. |
| `Voice STT: Disabled` or `Voice TTS: Disabled` | Missing `ggml-base.en.bin`, `piper.exe`, or `.onnx` voice file | Verify `whisper_model_path`, `piper_exe_path`, and `piper_model_path` in `config.toml` (or GUI **Settings**). |
| `No microphone / audio input device detected` | Microphone disconnected or disabled in Windows privacy settings | Check Windows **Settings → Privacy & security → Microphone** and ensure a default recording device is active. |

---

## Known Limitations

- **Unencrypted SQLite Storage:** [arthur_memory.db](arthur_memory.db) stores conversation history, `remember_fact` entries, indexed file chunks, and `audit_log` rows as standard unencrypted SQLite tables on disk. Avoid saving sensitive passwords/secrets into `remember_fact`.
- **GUI vs. CLI/Tray Wake-Word Parity:** The new desktop GUI (`gui`) supports Push-to-Talk (`Voice PTT`) and Piper TTS playback; hands-free always-listening wake-word detection (`"Hey Arthur"`) currently runs in `cli --listen` and `tray`.
- **Plugin Isolation Boundary:** External plugins (`plugins/*/plugin.json`) run as JSON-over-stdio subprocesses with sanitized environment variables, confirmation gating, and execution timeouts (`1–60s`), rather than OS-level AppContainer/VM sandboxing.
- **Small Model Tool-Calling Variance:** Compact 3B models (`qwen2.5:3b`) occasionally misformat complex nested tool arguments or omit inline `[1]` citations compared to 7B–8B models.
- **Mock-Backed CI Evaluations:** Automated RAG and Agent evaluation tests in CI run deterministically against local mock HTTP servers so they don't require downloading multi-GB models in CI; live model benchmarks should be run locally against your chosen Ollama model.
- **Windows-First Packaging:** Default `config.toml` paths, `.bat` launchers, and GitHub release artifacts target Windows 10/11 (`x86_64`). Linux and macOS users should build from source and adjust paths in `config.toml`.

---

## Roadmap

- [x] **Phase 1: Core Engine and CLI** - Sandboxed tool calling, Ollama HTTP client, safety confirmations, SQLite history.
- [x] **Phase 2: Offline Voice Input (STT)** - Microphone capture via `cpal` + local `whisper-rs` Push-to-Talk.
- [x] **Phase 3: Offline Voice Output (TTS)** - Text-to-speech feedback via local `Piper TTS` (ONNX voices) + `cpal` audio playback.
- [x] **Phase 4: Wake-Word and Voice Activity Detection (VAD)** - Hands-free listening via `earshot` neural VAD and configurable wake phrases (`"Hey Arthur"`).
- [x] **Phase 5: Background Daemon and System Tray** - System tray service (`tray-icon`) with `Ctrl+Shift+Space` global hotkey (`global-hotkey`), wake-word standby toggle, and native OS confirmation dialogs (`rfd`).
- [x] **Phase 6: Local Vector Memory and RAG** - Incremental file indexing, SQLite vector storage, Ollama embeddings (`nomic-embed-text`), and hybrid cosine/lexical retrieval (`index_notes`, `search_notes`, `remember_fact`).
- [x] **Phase 7: Proactive Watchers** - Background tray monitors for low battery, low disk space, and new completed downloads with cooldown/hysteresis deduplication.

---

## Testing & Verification

Automated unit and security tests cover path traversal, symlink/junction escapes, unauthorized directory access, Recycle Bin deletion/recovery, permission confirmation enforcement, malformed Ollama responses, Ollama crash/missing-model error handling, and RAG retrieval accuracy:

```bash
cargo test --workspace -- --test-threads=1
```

See [test_proof.log](test_proof.log) for the latest local test run log, or the [GitHub Actions CI](https://github.com/Arthur-911/arthur_gpt/actions/workflows/ci.yml) tab for automated builds and tests on every push.

---

## License

This project is licensed under the [MIT License](LICENSE).
