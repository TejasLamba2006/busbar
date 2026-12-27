// Stands in for an OpenAI-compatible provider: one model, one fixed chat answer.
import { createServer } from "node:http";

createServer((request, response) => {
  request.resume();
  request.on("end", () => {
    console.log(request.method, request.url);
    response.setHeader("content-type", "application/json");
    if (request.url.endsWith("/models")) return response.end(JSON.stringify({ data: [{ id: "mock-model" }] }));
    response.end(JSON.stringify({
      id: "chatcmpl-mock", object: "chat.completion", created: 0, model: "mock-model",
      choices: [{ index: 0, message: { role: "assistant", content: "hello from the mock upstream" }, finish_reason: "stop" }],
      usage: { prompt_tokens: 3, completion_tokens: 5, total_tokens: 8 },
    }));
  });
}).listen(39123, "127.0.0.1", () => console.log("mock upstream on 39123"));
