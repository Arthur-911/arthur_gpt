# Arthur GPT: Local, Offline PC Assistant (Rust)

A privacy-first, 100% offline personal PC assistant written in idiomatic Rust (2021 edition). 
Arthur GPT converts natural language requests into strictly validated, structured tool calls executed locally by your machine.

---

## Core Principle

**The LLM never executes anything directly.**
1. The user asks a question or makes a request.
2. The local LLM generates a structured tool call schema.
3. The Rust core enforces **Sandbox path isolation** and checks **Permission Levels**.
4. The tool executes natively, and the raw output is sent back to the LLM.
5. The LLM summarizes the result in clear, conversational English.

---

## Architecture

This project is structured as a clean Cargo workspace:
- **`core` (Library crate)**:
  - `brain.rs`: Orchestrator managing conversation state, tool execution, output truncation, and a maximum of 5 iterations per turn.
  - `llm.rs`: Lightweight HTTP client for Ollama (`/api/chat` with tools) using `reqwest` + `serde`.
  - `tools/`:
    - `files.rs`: `list_dir`, `folder_sizes` (sorted, human-readable, skips symlinks & unreadable folders), `find_files`, `read_text_file` (size-capped).
    - `system.rs`: `disk_usage`, `list_processes`, `battery_status`.
    - `actions.rs`: `open_app`, `move_file`, `delete_file` (to Recycle Bin only via `trash`).
  - `permissions.rs`: `PermissionLevel` (`Safe`, `Confirm`) and `Confirmer`, `InputSource`, `OutputSink` traits.
  - `sandbox.rs`: Path canonicalization, `..` traversal prevention, and allowed-roots enforcement.
  - `memory.rs`: SQLite conversation and tool-call logging via `rusqlite` (bundled).
  - `voice.rs`: Offline microphone capture (`cpal`), 16 kHz mono resampling, and local Whisper STT (`whisper-rs`).
  - `config.rs`: `config.toml` parser with sensible defaults.
- **`cli` (Binary crate)**:
  - Interactive terminal loop with `rustyline` command history + Push-to-Talk voice input (`/voice`, `/talk`, `--voice`).
  - Terminal implementations of `InputSource`, `OutputSink`, and `Confirmer` (typed `[y/N]` prompt).

---

## Setup & Prerequisites

### 1. Rust Toolchain
Ensure Rust (stable 2021) is installed:
```bash
rustc --version
cargo --version
```

### 2. Ollama & Local LLM
1. Install Ollama from [ollama.com](https://ollama.com).
2. Set model storage directory (optional, to keep models in a specific drive):
   ```powershell
   $env:OLLAMA_MODELS = "C:\arthur_antigravity_shi\models"
   ```
3. Pull the recommended 3B model (fits 100% in 4GB GPU VRAM):
   ```bash
   ollama pull qwen2.5:3b
   ```
4. Verify Ollama is running:
   ```bash
   ollama serve
   ```

---

## Configuration (`config.toml`)

Create or customize `config.toml` in the project root:

```toml
model = "qwen2.5:3b"
ollama_url = "http://127.0.0.1:11434"
allowed_roots = [
    "C:\\arthur_antigravity_shi",
    "C:\\Users\\<USER>\\Documents",
    "C:\\Users\\<USER>\\Downloads"
]
max_tool_output_bytes = 4096
db_path = "arthur_memory.db"
whisper_model_path = "C:\\arthur_antigravity_shi\\ai\\voice\\whisper\\ggml-base.en.bin"
voice_language = "en"
```

---

## Running the Assistant

Start the interactive CLI (text + voice commands):
```bash
cargo run -p cli
```

Start directly in Push-to-Talk voice mode:
```bash
cargo run -p cli -- --voice
```

### Voice Controls (Phase 2)
* `/voice`: Toggle continuous Push-to-Talk mode (press **Enter** to start recording, **Enter** again to stop & transcribe).
* `/talk`: Record a single voice command while staying in text mode.

### Example Commands
* **Storage & Folders**:
  * `"How much storage does each folder in my Documents use?"`
  * `"Check all folders in C:\arthur_antigravity_shi and list their sizes."`
* **Files**:
  * `"Find all PDF files in my Downloads folder."`
  * `"Read the first few lines of notes.txt in my workspace."`
* **System**:
  * `"Show me the current disk usage across all drives."`
  * `"What processes are taking up the most memory right now?"`
  * `"What is my laptop battery status?"`
* **Actions (Interactive Confirmation Required)**:
  * `"Move C:\arthur_antigravity_shi\file.txt to C:\arthur_antigravity_shi\archive\file.txt"`
  * `"Delete old_log.txt from C:\arthur_antigravity_shi"` *(Moves safely to Recycle Bin)*
  * `"Open notepad"`

---

## Future Phases (How Later Features Plug In)

The architecture is built from first principles with trait-based decoupling so future phases require **zero changes to the core engine**:

1. **Voice Input (STT)** — *Implemented in Phase 2*:
   * `core/src/voice.rs` captures microphone audio via `cpal`, resamples to 16 kHz mono, and transcribes locally via `whisper-rs` (`ggml-base.en.bin`).
2. **Voice Output (TTS)**:
   * Implement `OutputSink` with `Piper TTS` (`piper.exe`) running as a fast local subprocess using ONNX voices.
3. **Wake-Word & VAD**:
   * Wrap `InputSource` with `openWakeWord` to listen for trigger phrases (e.g. *"Hey Arthur"*) before activating transcription.
4. **System Tray Daemon**:
   * Replace `cli/src/main.rs` with a background daemon using `tray-icon` that provides a floating HUD or global keyboard shortcut.
5. **RAG & Memory**:
   * Augment `memory.rs` with sqlite-vec / local embeddings to index personal notes and files for semantic retrieval.
