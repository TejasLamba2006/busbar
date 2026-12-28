//! Native upstream stream and token-usage contracts for dedicated executors.

use std::sync::Arc;

use futures::StreamExt;
use busbar_core::{ClientFormat, Usage};
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};

use super::{exec::exec, support::{Reply, mock}};
use crate::{ExecBody, Executor, providers::{autoclaw::AutoclawExecutor, bedrock::BedrockExecutor, free_pi::FreePiExecutor, zcode::ZcodeExecutor}};


#[derive(Clone)]
struct Row { name:&'static str, executor:Arc<dyn Executor>, provider:&'static str, model:&'static str, format:ProviderFormat, body:Value, credential:&'static str, usage:Usage }
fn rows()->Vec<Row>{vec![
Row{name:"zcode",executor:Arc::new(ZcodeExecutor),provider:"zcode",model:"claude-sonnet-5",format:ProviderFormat::Claude,body:json!({"model":"claude-sonnet-5","max_tokens":20,"messages":[{"role":"user","content":"hi"}]}),credential:"jwt",usage:Usage{prompt_tokens:7,completion_tokens:2,..Default::default()}},
Row{name:"bedrock",executor:Arc::new(BedrockExecutor),provider:"bedrock",model:"us.anthropic.claude-sonnet-5",format:ProviderFormat::Claude,body:json!({"model":"us.anthropic.claude-sonnet-5","max_tokens":20,"messages":[{"role":"user","content":"hi"}]}),credential:"secret",usage:Usage{prompt_tokens:5,completion_tokens:2,..Default::default()}},
Row{name:"free_pi",executor:Arc::new(FreePiExecutor{leases:None}),provider:"free-pi",model:"m",format:ProviderFormat::OpenAi,body:json!({"model":"m","messages":[{"role":"user","content":"hi"}],"prompt_cache_key":"fixture"}),credential:"hdr.eyJzdWIiOiJ1c2VyIiwiZXhwIjo0MTAyNDQ0ODAwfQ.sig",usage:Usage{prompt_tokens:7,completion_tokens:2,..Default::default()}},
Row{name:"autoclaw",executor:Arc::new(AutoclawExecutor),provider:"autoclaw",model:"zai_glm-5.3-flash",format:ProviderFormat::OpenAi,body:json!({"model":"zai_glm-5.3-flash","messages":[{"role":"user","content":"hi"}]}),credential:"refresh|device|app-key",usage:Usage{prompt_tokens:7,completion_tokens:2,..Default::default()}},
]}

fn held_sse(ctype:&'static str,first:&'static str,second:&'static str,tail:&'static str,_hold:bool,_key:&'static str)->Reply{Reply::new(200,format!("{first}{second}{tail}")).header("content-type",ctype)}

fn native(row:&Row,req:&super::support::Recorded,hold:bool)->Reply{
 if row.name=="autoclaw"&&req.path=="/userapi/v1/refresh"{return Reply::new(200,r#"{"code":0,"data":{"access_token":"access"}}"#).header("content-type","application/json");}
 if row.name=="autoclaw"{if !req.json()["stream"].as_bool().unwrap_or(false){return Reply::new(200,r#"{"choices":[{"message":{"content":"Hello"}}],"usage":{"prompt_tokens":7,"completion_tokens":2}}"#).header("content-type","application/json");}return held_sse("text/event-stream","data: {\"id\":\"chatcmpl-x\",\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n","data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n","data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n",hold,row.name);}
 if row.name=="bedrock"{if !req.headers.get("accept").and_then(|v|v.to_str().ok()).is_some_and(|v|v.contains("eventstream")){return Reply::new(200,r#"{"id":"msg_1","type":"message","content":[{"type":"text","text":"Hello"}],"usage":{"input_tokens":5,"output_tokens":2}}"#).header("content-type","application/json");}let events=[r#"{"type":"message_start","message":{"id":"msg_1","model":"us.anthropic.claude-sonnet-5","usage":{"input_tokens":5,"output_tokens":0}}}"#,r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}"#,r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":5,"output_tokens":2}}"#,r#"{"type":"message_stop"}"#];return Reply::new(200,crate::providers::bedrock::tests::test_event_stream(&events)).header("content-type","application/vnd.amazon.eventstream");}
 if row.name=="commandcode"&&!req.headers.get("accept").and_then(|v|v.to_str().ok()).is_some_and(|v|v.contains("event-stream")){return Reply::new(200,r#"{"id":"x","object":"chat.completion","choices":[{"message":{"content":"Hello"},"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":2}}"#).header("content-type","application/json");}
 if row.name=="zcode" && !req.json()["stream"].as_bool().unwrap_or(false){return Reply::new(200,r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-5","content":[{"type":"text","text":"Hello"}],"stop_reason":"end_turn","usage":{"input_tokens":7,"output_tokens":2}}"#).header("content-type","application/json");}
 if row.name=="zcode" && req.json()["stream"]==true{let first="event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-sonnet-5\",\"usage\":{\"input_tokens\":7,\"output_tokens\":0}}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n";let second="event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n";let tail="event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":7,\"output_tokens\":2}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";return held_sse("text/event-stream",first,second,tail,hold,row.name);}
 if row.name=="free_pi"{if !req.json()["stream"].as_bool().unwrap_or(false){return Reply::new(200,r#"{"choices":[{"message":{"content":"Hello"}}],"usage":{"prompt_tokens":7,"completion_tokens":2}}"#).header("content-type","application/json");}return held_sse("text/event-stream","data: {\"id\":\"chatcmpl-x\",\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n","data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n","data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n",hold,row.name);}
 Reply::new(404,"{}")
}

fn request_for(row:&Row,url:&str,stream:bool)->crate::ExecRequest{let mut req=exec(row.provider,row.model,url,row.format,ClientFormat::Chat,row.body.clone(),stream);req.credential=row.credential.into();req.conn_data.insert("baseUrl".into(),json!(url));if row.name=="bedrock"{req.conn_data.insert("accessKeyId".into(),json!("AKIAIOSFODNN7EXAMPLE"));req.conn_data.insert("region".into(),json!("us-east-1"));}
 if row.name=="zcode"{req.conn_data.insert("deviceId".into(),json!("device"));req.conn_data.insert("deviceMid".into(),json!("mid"));req.conn_data.insert("accountUUID".into(),json!("acct"));req.conn_data.insert("sessionSeed".into(),json!("seed"));}
 if row.name=="freebuff"{req.connection_id="contract-freebuff".into();req.session_id="contract-freebuff".into();}
 if row.name=="free_pi"{req.body["stream"]=json!(stream);req.conn_data.insert("freePiClientVersion".into(),json!("0.6.28"));req.upstream.url=format!("{url}/v1/chat/completions");}
 if row.name=="autoclaw"{req.upstream.url=format!("{url}/autoclaw-proxy/proxy/autoclaw/chat/completions");}
 if row.name=="windsurf"{req.upstream.url=format!("{url}/chat");}
 if row.name=="kiro"{req.conn_data.insert("region".into(),json!("us-east-1"));}req}

async fn run_contract(row:Row){let row_case=row.clone();let upstream=mock(move|_,request|native(&row_case,request,false)).await;let result=row.executor.execute(request_for(&row,&upstream.url,true)).await;assert!(result.is_ok(),"{} streaming error: {:?}",row.name,result.err());let response=result.unwrap();let ExecBody::Stream(mut stream)=response.body else{panic!("{} stream request buffered",row.name)};let mut output=String::new();while let Some(item)=stream.next().await{output.push_str(&String::from_utf8_lossy(&item.expect("stream frame")));}assert!(output.contains("Hel"),"{} first content delta absent: {output}",row.name);let usage=response.metrics.usage().unwrap_or_default();let want=match row.name{"bedrock"=>(5,2),_ => (7,2)};assert_eq!((usage.prompt_tokens,usage.completion_tokens),want,"{} stream usage",row.name);let row_case=row.clone();let nonstream_server=mock(move|_,request|native(&row_case,request,false)).await;let nonstream=row.executor.execute(request_for(&row,&nonstream_server.url,false)).await.expect("nonstream execution");let got=nonstream.metrics.usage().unwrap_or_default();assert_eq!((got.prompt_tokens,got.completion_tokens),(row.usage.prompt_tokens,row.usage.completion_tokens),"{} nonstream usage",row.name);}

#[tokio::test]
async fn native_stream_usage_contracts(){for row in rows(){run_contract(row).await;}}

