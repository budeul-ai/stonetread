// Use the same client and RxJS installation as the web app.
import fs from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const local = fileURLToPath(new URL("./node_modules/", import.meta.url));
export const webNodeModules = process.env.WEB_NODE_MODULES ??
  (fs.existsSync(path.join(local, "@ag-ui/client")) ? local :
    fileURLToPath(new URL("../../../../../agent-navigator-web/node_modules/", import.meta.url)));
const clientDir = fs.realpathSync(path.join(webNodeModules, "@ag-ui/client"));
const requireFromClient = createRequire(path.join(clientDir, "package.json"));
export const client = await import(pathToFileURL(path.join(clientDir, "dist/index.mjs")).href);
export const clientVersion = requireFromClient("./package.json").version;
export const rxjs = requireFromClient("rxjs");
