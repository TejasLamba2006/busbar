import { describe, it, expect } from "vitest";
import { detectClientTool, isNativePassthrough } from "../../open-sse/utils/clientDetector.js";

describe("detectClientTool: Claude Code identity", () => {
  it("treats a claude-cli UA as Claude Code", () => {
    expect(detectClientTool({ "user-agent": "claude-cli/2.1.345 (external, sdk-cli)", "x-app": "cli" })).toBe("claude");
  });

  it("does not treat x-app: cli alone as Claude Code", () => {
    const tool = detectClientTool({ "user-agent": "omp/19.5.1", "x-app": "cli" });
    expect(tool).toBeNull();
    expect(isNativePassthrough(tool, "claude")).toBe(false);
  });
});
