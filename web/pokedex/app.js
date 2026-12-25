import { start } from "../playground.js";
import { PRESETS } from "./presets.js";

start({
  store: "mentat-datalog-pokedex/v1",
  presets: PRESETS,
  url: new URL("./data/pokedex.dl", import.meta.url),
  loaded: "the Pokédex",
});
