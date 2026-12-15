/**
 * Rust 側 classifier::ollama::is_local_ollama と同一の判定（表示用）。
 * 送信境界の判定そのものは Rust 側が持つ。ここは警告を出すためだけに使う。
 */
export function isLocalOllama(endpoint: string, model: string): boolean {
  const m = model.trim();
  const tag = m.includes(":") ? m.slice(m.lastIndexOf(":") + 1).toLowerCase() : "";
  const cloudModel = tag === "cloud" || tag.endsWith("-cloud");
  let host: string;
  try {
    host = new URL(endpoint).hostname.toLowerCase();
  } catch {
    return false;
  }
  const loopback =
    host === "localhost" || host === "[::1]" || /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(host);
  return loopback && !cloudModel;
}
