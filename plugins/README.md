# Arthur GPT External Plugins

Developers can add new tools **without modifying `core`** by placing a folder inside `plugins/` containing a `plugin.json` manifest:

```json
{
  "name": "my_custom_tool",
  "description": "Describe what this tool does for the LLM",
  "command": "python",
  "args": ["tool.py"],
  "permission": "confirm",
  "timeout_secs": 10,
  "parameters_schema": {
    "type": "object",
    "properties": {
      "query": { "type": "string", "description": "Input text" }
    },
    "required": ["query"]
  }
}
```

### Runtime Contract
- Arthur GPT passes the JSON arguments on `stdin` and reads UTF-8 text output from `stdout` (capped at 32 KB).
- `permission` defaults to `"confirm"` (requiring user approval) unless explicitly set to `"safe"`.
- Subprocesses run with a sanitized environment and strict `timeout_secs` (1–60s).
