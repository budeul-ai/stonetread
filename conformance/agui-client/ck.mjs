// Loads the real @copilotkit/core 1.88.0 that nodeul-web's react-core links to.
import fs from "node:fs";
import { pathToFileURL } from "node:url";
import { WEB_NODE_MODULES } from "./harness.mjs";

const REACT_CORE = fs.realpathSync(WEB_NODE_MODULES + "/@copilotkit/react-core");
export const CK_CORE_DIR = fs.realpathSync(REACT_CORE + "/../core");
export const ckVersion = JSON.parse(fs.readFileSync(CK_CORE_DIR + "/package.json", "utf8")).version;
export const ck = await import(pathToFileURL(CK_CORE_DIR + "/dist/index.mjs").href);
export const { CopilotKitCore } = ck;
