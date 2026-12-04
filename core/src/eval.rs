use crate::brain::Brain;
use crate::permissions::Confirmer;
use anyhow::Result;

#[derive(Debug, Clone)]
pub struct AgentEvalCase {
    pub name: String,
    pub prompt: String,
    /// Tools that must be invoked during this turn.
    pub expected_tools: Vec<String>,
    /// Tools that must NOT be invoked (e.g. wrong or unsafe tool choice).
    pub forbidden_tools: Vec<String>,
    /// Substrings that must appear in the final response (case-insensitive) for task completion.
    pub expected_output_substrings: Vec<String>,
    /// Substrings indicating hallucination / fabrication (must NOT appear).
    pub forbidden_output_substrings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AgentEvalCaseResult {
    pub name: String,
    pub tool_selection_ok: bool,
    pub no_forbidden_tools: bool,
    pub no_hallucination: bool,
    pub task_completed: bool,
    pub actual_tools: Vec<String>,
    pub response: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AgentEvalReport {
    pub total_cases: usize,
    pub tool_selection_accuracy: f32,
    pub hallucination_rate: f32,
    pub task_completion_rate: f32,
    pub results: Vec<AgentEvalCaseResult>,
}

/// Evaluate a `Brain` across benchmark cases measuring tool selection, hallucinations, and task completion.
pub async fn evaluate_agent_cases(
    brain: &mut Brain,
    cases: &[AgentEvalCase],
    confirmer: &dyn Confirmer,
) -> Result<AgentEvalReport> {
    if cases.is_empty() {
        return Ok(AgentEvalReport {
            total_cases: 0,
            tool_selection_accuracy: 0.0,
            hallucination_rate: 0.0,
            task_completion_rate: 0.0,
            results: Vec::new(),
        });
    }

    let mut results = Vec::with_capacity(cases.len());
    let mut tool_ok_count = 0usize;
    let mut hallucination_count = 0usize;
    let mut completion_count = 0usize;

    for case in cases {
        let before_tools = brain.recorded_tool_names().len();
        match brain.process_user_input(&case.prompt, confirmer).await {
            Ok(response) => {
                let actual_tools = brain.recorded_tool_names()[before_tools..].to_vec();
                let lower_resp = response.to_lowercase();

                let expected_ok = case
                    .expected_tools
                    .iter()
                    .all(|t| actual_tools.iter().any(|a| a == t));
                let no_forbidden = case
                    .forbidden_tools
                    .iter()
                    .all(|t| !actual_tools.iter().any(|a| a == t));
                let tool_selection_ok = expected_ok && no_forbidden;

                let has_hallucination = case
                    .forbidden_output_substrings
                    .iter()
                    .any(|s| lower_resp.contains(&s.to_lowercase()));
                let no_hallucination = !has_hallucination;

                let outputs_ok = case
                    .expected_output_substrings
                    .iter()
                    .all(|s| lower_resp.contains(&s.to_lowercase()));
                let task_completed = tool_selection_ok && no_hallucination && outputs_ok;

                if tool_selection_ok {
                    tool_ok_count += 1;
                }
                if has_hallucination {
                    hallucination_count += 1;
                }
                if task_completed {
                    completion_count += 1;
                }

                results.push(AgentEvalCaseResult {
                    name: case.name.clone(),
                    tool_selection_ok,
                    no_forbidden_tools: no_forbidden,
                    no_hallucination,
                    task_completed,
                    actual_tools,
                    response,
                    error: None,
                });
            }
            Err(e) => {
                results.push(AgentEvalCaseResult {
                    name: case.name.clone(),
                    tool_selection_ok: false,
                    no_forbidden_tools: true,
                    no_hallucination: true,
                    task_completed: false,
                    actual_tools: Vec::new(),
                    response: String::new(),
                    error: Some(e.to_string()),
                });
            }
        }
    }

    let total = cases.len() as f32;
    Ok(AgentEvalReport {
        total_cases: cases.len(),
        tool_selection_accuracy: tool_ok_count as f32 / total,
        hallucination_rate: hallucination_count as f32 / total,
        task_completion_rate: completion_count as f32 / total,
        results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::memory::Memory;
    use crate::sandbox::Sandbox;
    use crate::tools::files::ListDirTool;
    use crate::tools::system::DiskUsageTool;
    use crate::tools::ToolRegistry;
    use async_trait::async_trait;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use tempfile::tempdir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct AlwaysDeny;
    #[async_trait]
    impl Confirmer for AlwaysDeny {
        async fn confirm(&self, _action: &str, _details: &str) -> Result<bool> {
            Ok(false)
        }
    }

    async fn spawn_eval_mock(bodies: Vec<String>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let queue = Arc::new(Mutex::new(VecDeque::from(bodies)));

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let Some(body) = queue.lock().unwrap().pop_front() else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let _ = socket.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        format!("http://{}", addr)
    }

    #[tokio::test]
    async fn test_agent_evaluation_measures_accuracy_hallucination_and_completion() {
        let dir = tempdir().expect("tempdir");
        std::fs::write(dir.path().join("hello.txt"), "hi").expect("write");

        let responses = vec![
            // Case 1 (pass): calls disk_usage and returns grounded summary
            serde_json::json!({
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{ "function": { "name": "disk_usage", "arguments": {} } }]
                }
            })
            .to_string(),
            serde_json::json!({
                "message": { "role": "assistant", "content": "System storage drives checked." }
            })
            .to_string(),
            // Case 2 (fail): skips list_dir and hallucinates non-existent secret.pdf
            serde_json::json!({
                "message": {
                    "role": "assistant",
                    "content": "Your folder contains secret.pdf (999 GB)."
                }
            })
            .to_string(),
        ];

        let url = spawn_eval_mock(responses).await;
        let mut cfg = Config::default();
        cfg.ollama_url = url;
        cfg.allowed_roots = vec![dir.path().to_path_buf()];
        cfg.db_path = dir.path().join("eval.db");

        let sandbox = Arc::new(Sandbox::new(&cfg.allowed_roots).expect("sandbox"));
        let memory = Memory::new(&cfg.db_path).expect("memory");
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(DiskUsageTool));
        registry.register(Arc::new(ListDirTool::new(sandbox)));

        let mut brain = Brain::new(cfg, registry, memory);

        let cases = vec![
            AgentEvalCase {
                name: "disk_check".to_string(),
                prompt: "Check my disk space".to_string(),
                expected_tools: vec!["disk_usage".to_string()],
                forbidden_tools: vec!["delete_file".to_string()],
                expected_output_substrings: vec!["storage".to_string()],
                forbidden_output_substrings: vec!["999 GB".to_string()],
            },
            AgentEvalCase {
                name: "list_dir_no_hallucination".to_string(),
                prompt: format!("List files in {}", dir.path().display()),
                expected_tools: vec!["list_dir".to_string()],
                forbidden_tools: vec![],
                expected_output_substrings: vec!["hello.txt".to_string()],
                forbidden_output_substrings: vec!["secret.pdf".to_string()],
            },
        ];

        let report = evaluate_agent_cases(&mut brain, &cases, &AlwaysDeny)
            .await
            .expect("eval");
        assert_eq!(report.total_cases, 2);
        assert!((report.tool_selection_accuracy - 0.5).abs() < 1e-6);
        assert!((report.hallucination_rate - 0.5).abs() < 1e-6);
        assert!((report.task_completion_rate - 0.5).abs() < 1e-6);
        assert!(report.results[0].task_completed);
        assert!(!report.results[1].no_hallucination);
    }
}
