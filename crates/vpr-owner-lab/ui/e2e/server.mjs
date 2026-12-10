import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { extname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url));
const files = new Map([
  ["/", "index.html"],
  ["/styles.css", "styles.css"],
  ["/app.js", "dist/app.js"],
  ["/tts-selector.js", "dist/tts-selector.js"],
  ["/interrupted-answer.js", "dist/interrupted-answer.js"],
  ["/owner-capture.js", "dist/owner-capture.js"],
  ["/voice-command-scheduler.js", "dist/voice-command-scheduler.js"],
  ["/provider-event-fence.js", "dist/provider-event-fence.js"],
  ["/bootstrap-context.js", "dist/bootstrap-context.js"],
  ["/media-runtime.js", "dist/media-runtime.js"],
  ["/session-runtime-state.js", "dist/session-runtime-state.js"],
  ["/evidence-export.js", "dist/evidence-export.js"],
  ["/vendor/livekit-client.umd.js", "dist/vendor/livekit-client.umd.js"],
  ["/reference-capture.js", "reference-capture.js"],
  ["/h3-clip.js", "h3-clip.js"],
  ["/mic-worklet.js", "mic-worklet.js"],
]);
const mime = new Map([
  [".html", "text/html; charset=utf-8"],
  [".css", "text/css; charset=utf-8"],
  [".js", "text/javascript; charset=utf-8"],
]);

createServer(async (request, response) => {
  const relative = files.get(request.url ?? "");
  if (!relative) {
    response.writeHead(404).end("not found");
    return;
  }
  try {
    const body = await readFile(join(root, relative));
    response.writeHead(200, { "content-type": mime.get(extname(relative)) ?? "application/octet-stream" });
    response.end(body);
  } catch {
    response.writeHead(500).end("fixture failure");
  }
}).listen(4173, "127.0.0.1");
