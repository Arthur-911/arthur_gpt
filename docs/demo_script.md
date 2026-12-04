# Arthur GPT — 45-Second Demo Video Script

Record with **Windows Game Bar (`Win + Alt + R`)** or **OBS Studio** with microphone audio enabled:

1. **0:00–0:10 — Launch Desktop GUI (`cargo run -p gui`)**
   - Show the **Chat & Voice** window, registered model (`qwen2.5:3b`), and loaded chat history.
2. **0:10–0:22 — Safe Tool + RAG Citation**
   - Ask: *"Check my disk space and search my notes for backup settings."*
   - Highlight the live **Tool Execution Status** sidebar (`Running tool` -> `[OK]`) and source citations (`[1] file:lines`).
3. **0:22–0:35 — Safety Confirmation Gate + Audit Trail**
   - Ask: *"Open notepad"* -> show the **Action Confirmation Required** popup (`Approve` / `Deny`).
   - Switch to **Tools & Audit Log** to show the recorded `approved`/`denied` audit entry.
4. **0:35–0:45 — Voice PTT & System Tray**
   - Click **Voice PTT**, speak a quick query, and show spoken Piper TTS output (or trigger `Ctrl+Shift+Space` in tray mode).

Upload the `.mp4` (or `.gif`) directly in GitHub's README editor (drag-and-drop) to embed it in the **Demo Video & Screenshots** section.
