// Loads the real @copilotkit/core 1.88.0 that agent-navigator-web's react-core links to.
import fs from "node:fs";
import { pathToFileURL } from "node:url";
import { webNodeModules } from "./client.mjs";

const installed = webNodeModules + "/@copilotkit/core";
const coreDir = fs.existsSync(installed) ? fs.realpathSync(installed) :
  fs.realpathSync(fs.realpathSync(webNodeModules + "/@copilotkit/react-core") + "/../core");
export const { CopilotKitCore } = await import(pathToFileURL(coreDir + "/dist/index.mjs").href);
