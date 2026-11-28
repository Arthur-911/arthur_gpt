use crate::config::Config;
use crate::llm::{ChatMessage, OllamaClient};
use crate::memory::Memory;
use crate::permissions::{Confirmer, PermissionLevel};
use crate::tools::ToolRegistry;
use anyhow::Result;
use std::path::PathBuf;
use tracing::{info, warn};

pub struct Brain {
    llm: OllamaClient,
    tools: ToolRegistry,
    memory: Memory,
    config: Config,
    messages: Vec<ChatMessage>,
    session_id: String,
}

impl Brain {
    pub fn new(
        config: Config,
        tools: ToolRegistry,
        memory: Memory,
    ) -> Self {
        let llm = OllamaClient::new(&config.ollama_url, &config.model);
        let session_id = format!("session_{}", std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0));

        let docs_path = if let Ok(profile) = std::env::var("USERPROFILE") {
            let onedrive = PathBuf::from(&profile).join("OneDrive").join("Documents");
            if onedrive.exists() {
                onedrive.to_string_lossy().to_string()
            } else {
                PathBuf::from(&profile).join("Documents").to_string_lossy().to_string()
            }
        } else {
            "Documents".to_string()
        };

        let system_prompt = format!(
            "You are Arthur GPT, a concise, helpful, and privacy-respecting local PC assistant. \
             You have access to local system and filesystem tools. \
             System Context: User Documents directory is at '{}'. Workspace is at 'C:\\\\arthur_antigravity_shi'. \
             Whenever the user asks about files, directories, storage, processes, battery, or disk status, \
             always invoke the appropriate tool using the full directory path instead of guessing. \
             When the user asks to remember something, index personal notes, or recall saved notes/documents, \
             use remember_fact, index_notes, or search_notes. \
             Provide direct, concise, and helpful answers once you receive tool outputs.",
            docs_path
        );

        let system_message = ChatMessage::system(system_prompt);

        Self {
            llm,
            tools,
            memory,
            config,
            messages: vec![system_message],
            session_id,
        }
    }

    pub async fn process_user_input(
        &mut self,
        user_input: &str,
        confirmer: &dyn Confirmer,
    ) -> Result<String> {
        let user_msg = ChatMessage::user(user_input);
        self.messages.push(user_msg.clone());
        let _ = self.memory.log_message(&self.session_id, "user", user_input);

        let mut iterations = 0;
        const MAX_ITERATIONS: usize = 5;

        loop {
            iterations += 1;
            if iterations > MAX_ITERATIONS {
                warn!("Reached maximum tool iterations (5). Breaking loop.");
                let limit_msg = "I reached the maximum number of tool executions for this turn. Here is the progress so far.";
                self.messages.push(ChatMessage {
                    role: "assistant".to_string(),
                    content: limit_msg.to_string(),
                    tool_calls: None,
                    name: None,
                });
                return Ok(limit_msg.to_string());
            }

            let schemas = self.tools.schemas();
            let response_msg = self.llm.chat(&self.messages, schemas).await?;

            if let Some(ref tool_calls) = response_msg.tool_calls {
                if tool_calls.is_empty() {
                    let content = response_msg.content.clone();
                    self.messages.push(response_msg);
                    let _ = self.memory.log_message(&self.session_id, "assistant", &content);
                    return Ok(content);
                }

                self.messages.push(response_msg.clone());

                for call in tool_calls {
                    let tool_name = &call.function.name;
                    let args = call.function.arguments.clone();
                    let args_str = serde_json::to_string(&args).unwrap_or_default();

                    info!("LLM requested tool: {} with args: {}", tool_name, args_str);

                    let tool_opt = self.tools.get(tool_name);
                    let tool_output = match tool_opt {
                        Some(tool) => {
                            let mut allowed = true;
                            if tool.permission() == PermissionLevel::Confirm {
                                let details = format!("Tool: {}\nArguments: {}", tool_name, args_str);
                                allowed = confirmer.confirm(tool_name, &details).await?;
                            }

                            if !allowed {
                                "Action cancelled by user.".to_string()
                            } else {
                                match tool.run(args).await {
                                    Ok(res) => res,
                                    Err(e) => format!("Error executing tool '{}': {}", tool_name, e),
                                }
                            }
                        }
                        None => format!("Error: tool '{}' does not exist in registry.", tool_name),
                    };

                    let _ = self.memory.log_tool_call(
                        &self.session_id,
                        tool_name,
                        &args_str,
                        &tool_output,
                    );

                    let max_bytes = self.config.max_tool_output_bytes;
                    let truncated_output = if tool_output.len() > max_bytes {
                        let mut truncated = tool_output[..max_bytes].to_string();
                        truncated.push_str("\n...[output truncated by Arthur GPT core]");
                        truncated
                    } else {
                        tool_output
                    };

                    let tool_res_msg = ChatMessage::tool_response(tool_name.clone(), truncated_output);
                    self.messages.push(tool_res_msg);
                }
            } else {
                let content = response_msg.content.clone();
                self.messages.push(response_msg);
                let _ = self.memory.log_message(&self.session_id, "assistant", &content);
                return Ok(content);
            }
        }
    }
}
