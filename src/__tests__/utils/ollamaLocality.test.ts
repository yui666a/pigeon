import { describe, it, expect } from "vitest";
import { isLocalOllama } from "../../utils/ollamaLocality";

describe("isLocalOllama", () => {
  it("loopback のエンドポイントとローカルモデルはローカル", () => {
    for (const ep of [
      "http://localhost:11434",
      "http://127.0.0.1:11434",
      "http://[::1]:11434/",
      "http://LOCALHOST:11434",
    ]) {
      expect(isLocalOllama(ep, "llama3.1:8b"), ep).toBe(true);
    }
  });

  it("loopback 以外のホストと解析できない URL はローカルではない", () => {
    for (const ep of [
      "http://192.168.1.10:11434",
      "https://ollama.example.com",
      "http://localhost.example.com:11434",
      "localhost:11434",
      "",
    ]) {
      expect(isLocalOllama(ep, "llama3.1:8b"), ep).toBe(false);
    }
  });

  it("タグが cloud / *-cloud のモデルはローカルではない", () => {
    for (const model of ["gpt-oss:120b-cloud", "glm-4.6:cloud", "x:7b-CLOUD", "x:cloud "]) {
      expect(isLocalOllama("http://localhost:11434", model), model).toBe(false);
    }
    expect(isLocalOllama("http://localhost:11434", "cloudy-llm:7b")).toBe(true);
  });
});
