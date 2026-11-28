# 🤖 Arthur GPT

> **A 100% offline, privacy-first PC assistant built from scratch in Rust.**  
> Powered by local LLMs via Ollama, on-device Whisper speech-to-text, and strict native sandboxing. No cloud APIs, no subscriptions, no tracking, and no blind shell execution.

[![Rust](https://img.shields.io/badge/rust-2021_edition-orange.svg)](https://www.rust-lang.org)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Offline](https://img.shields.io/badge/offline-100%25-green.svg)](#core-philosophy)
[![Ollama](https://img.shields.io/badge/Ollama-local_llm-purple.svg)](https://ollama.com)

---

## 💡 Why I Built This

Most AI desktop assistants today fall into one of two frustrating traps:
1. **Cloud-locked and invasive:** They upload your personal files, voice recordings, and queries to remote corporate servers.
2. **Reckless execution:** Many open-source "autonomous agents" simply hand a raw bash/cmd shell to an LLM and pray it doesn't run a destructive command or delete something important.

I wanted a personal assistant like Jarvis that actually belongs to me—one that runs completely on my local hardware, responds to my voice, can inspect my system, and is **safe by design**. 

In Arthur GPT, **the LLM is strictly an orchestrator, never a direct executor**. The model chooses structured tools from a schema; my Rust core canonicalizes paths, enforces strict filesystem sandbox roots, prompts me with `[y/N]` before performing any modifying action, and then lets the LLM summarize the result in friendly English.

---

## ✨ Features (What Arthur Can Do Today)

### 🎙️ 1. Local Voice (Push-to-Talk) & Text Interface
- **Hybrid Input:** Chat in the terminal using standard text, or jump into voice mode with `/talk` or `/voice`.
- **Local Speech-to-Text:** Audio is captured directly from your microphone via `cpal`, resampled to 16 kHz mono, and transcribed entirely offline using `whisper-rs` (bundled with `ggml-base.en.bin`). Zero audio ever leaves your computer.

### 🛡️ 2. Native System & Filesystem Tools
- **Subfolder Storage Analyzer (`folder_sizes`):** Recursively calculates directory sizes, skips symlinks and inaccessible folders, and returns human-readable sizes sorted from largest to smallest.
- **Find Files (`find_files`):** Fast multi-threaded search by partial name, file extension, or minimum file size.
- **Inspect Files (`read_text_file`):** Reads text files with safety byte-caps to prevent blowing up the LLM context window.
- **Hardware Telemetry (`disk_usage`, `list_processes`, `battery_status`):** Real-time disk capacity across all mounted drives, top CPU/RAM-consuming processes, and laptop battery health/charging state.

### 🔒 3. Built-in Security & Safety Guardrails
- **Strict Path Sandboxing:** Arthur only operates within directories explicitly configured in `config.toml` (e.g., your project folder, Documents, Downloads). Any attempt to access outside directories or escape via `..` traversal is rejected immediately.
- **Interactive Action Confirmations:** Tools that make changes (`open_app`, `move_file`, `delete_file`) pause execution and require typing `y` or `yes` in the console.
- **Recycle Bin Only:** The delete tool moves files to the OS Recycle Bin (`trash` crate)—it **never** performs permanent deletion.
- **Persistent SQLite Memory:** All turns and tool calls are logged locally to `arthur_memory.db` for inspection and debugging.

---

## 🏗️ Architecture & How It Works

```
 User (Voice or Text)
          │
          ▼
   [ CliInputSource ] ──(Microphone audio ──> cpal ──> Whisper STT)
          │
          ▼
   [ Arthur Brain ] ──> Ollama HTTP API (/api/chat with tool schemas)
          │
          ├──> Model requests a tool (e.g. `folder_sizes`, `disk_usage`)
          │
          ▼
   [ Sandbox & Permissions Guard ]
          │  ├── Is path inside allowed roots? (Checks canonical path)
          │  └── Does action require confirmation? (Prompts [y/N] if needed)
          │
          ▼
   [ Native Rust Tool Execution ] (Sysinfo / Walkdir / Trash / Open)
          │
          ▼
   [ Brain summaries output ] ──> OutputSink (Terminal printout)
```

The workspace is organized into two distinct crates so the engine can eventually power a background tray service or voice daemon without rewriting anything:

* **`core` (Library):** Contains the orchestrator (`brain.rs`), Ollama client (`llm.rs`), native tools (`tools/`), sandbox guard (`sandbox.rs`), permission traits (`permissions.rs`), SQLite logger (`memory.rs`), and the local Whisper engine (`voice.rs`).
* **`cli` (Binary):** Terminal runner with line editing, history, color formatting, and the Push-to-Talk audio loop.

---

## 🚀 Quickstart

### Prerequisites
1. **Rust:** Stable 2021 toolchain (`rustc` & `cargo`).
2. **Ollama:** Download from [ollama.com](https://ollama.com) and pull your preferred lightweight model:
   ```bash
   ollama pull qwen2.5:3b
   ollama serve
   ```
   *(Qwen 2.5 3B is the default—it has great tool-calling capabilities and runs comfortably in 4 GB of VRAM).*
3. **Whisper Model (for Voice Input):** Download a GGML model (such as `ggml-base.en.bin` ~147 MB) and place it on your machine.

---

### Installation & Configuration

1. **Clone the repository:**
   ```bash
   git clone https://github.com/Arthur-911/arthur_gpt.git
   cd arthur_gpt
   ```

2. **Configure your paths in `config.toml`:**
   ```toml
   model = "qwen2.5:3b"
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
   ```

3. **Run the assistant:**
   ```bash
   # Standard mode (type commands or use /talk for one-off voice)
   cargo run -p cli

   # Or launch directly into Push-to-Talk voice mode
   cargo run -p cli -- --voice
   ```
   *(On Windows, you can also double-click `run_arthur.bat` to launch automatically).*

---

## 💬 Things You Can Ask Arthur

Here are some real prompts Arthur handles out-of-the-box:

* **Storage & Cleanup:**
  * *"How much space is each folder in my Documents directory using?"*
  * *"Check my C: drive and tell me how much storage is free."*
* **Finding & Reading Files:**
  * *"Find all PDF files in my Downloads folder."*
  * *"Show me the first few lines of my notes.txt file."*
* **System Stats:**
  * *"What processes are eating up the most memory right now?"*
  * *"Is my laptop plugged in, and what's my battery percentage?"*
* **Actions (Interactive approval prompt will pop up):**
  * *"Open notepad"*
  * *"Move old_report.pdf to the archive folder"*
  * *"Delete test_file.tmp from my workspace"* *(safely sent to Recycle Bin)*

---

## 🗺️ What's Next (Roadmap)

I am building Arthur GPT in focused, modular phases:

- [x] **Phase 1: Core Engine & Interactive CLI** — Sandboxed tool calling, Ollama client, safety confirmations, SQLite history.
- [x] **Phase 2: Offline Voice Input (STT)** — Hardware mic capture via `cpal` + local `whisper-rs` Push-to-Talk.
- [ ] **Phase 3: Offline Voice Output (TTS)** — Speaking responses aloud using a local `Piper TTS` subprocess with ONNX voices.
- [ ] **Phase 4: Wake-Word & Voice Activity Detection (VAD)** — Always-listening mode triggered by *"Hey Arthur"*.
- [ ] **Phase 5: Background Daemon & System Tray** — Minimizing to the system tray with a global hotkey HUD.
- [ ] **Phase 6: Local Vector Memory & RAG** — Indexing personal notes using local embeddings (`sqlite-vec`) for semantic recall.

---

## 📜 License

This project is open-source under the [MIT License](LICENSE). Feel free to use, modify, and build upon it!
