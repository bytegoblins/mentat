import { start } from "./playground.js";
import { DATA, PRESETS } from "./presets.js";

start({ store: "mentat-datalog/v1", presets: PRESETS, data: DATA, loaded: "people and films" });
