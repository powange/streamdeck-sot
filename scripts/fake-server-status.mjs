#!/usr/bin/env node
// Writes a fake status file of the sot-server helper, to check the "Server" key without the helper or the game.
// Works from Windows or from WSL (the file goes to the Windows %LOCALAPPDATA%\sot-server\status.json).
//
// Usage: npm run fake-server -- <scenario> [ip] [port] [region]
//   missing      delete the file                    -> "Helper non installé"
//   stale        heartbeat 1 min old                -> "Helper arrêté"
//   unreadable   invalid JSON                       -> "Helper fichier illisible"
//   future       format version 2                   -> "Plugin à mettre à jour"
//   denied       helper without administrator rights -> "Helper sans droits admin"
//   closed | launching | menu | resolving
//   server       in game on a known server (default 20.33.49.115 31260 westeurope)
//   demo         cycles through every live state, 6 s each, with two different servers
// Live scenarios keep refreshing the heartbeat every 2 s until Ctrl+C; the key then shows "Helper arrêté" after 15 s.

import { execFileSync } from "node:child_process";
import { mkdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

function localAppData() {
	if (process.platform === "win32") return process.env.LOCALAPPDATA;
	const windowsPath = execFileSync("powershell.exe", ["-NoProfile", "-Command", '[Environment]::GetFolderPath("LocalApplicationData")'], {
		encoding: "utf8",
	}).trim();
	return execFileSync("wslpath", ["-u", windowsPath], { encoding: "utf8" }).trim();
}

const dir = join(localAppData(), "sot-server");
const file = join(dir, "status.json");

/** Same atomic write the helper must do: temporary file, then rename. */
function write(content) {
	mkdirSync(dir, { recursive: true });
	const tmp = `${file}.tmp`;
	writeFileSync(tmp, typeof content === "string" ? content : JSON.stringify(content, null, 2));
	renameSync(tmp, file);
}

function status(game, extra = {}) {
	return { version: 1, updatedAt: new Date().toISOString(), game, host: null, server: null, ...extra };
}

const joinedAt = new Date(Date.now() - 17 * 60_000).toISOString();

function inGame(ip, port, region, since = joinedAt) {
	return status("in-game", { host: "51.103.72.36", server: { ip, port: Number(port), since, region } });
}

/** Rewrites the file every 2 s (fresh heartbeat) with what `build` returns, until Ctrl+C. */
function live(build) {
	const tick = () => write(build());
	tick();
	setInterval(tick, 2_000);
	console.log(`Writing ${file} every 2 s, Ctrl+C to stop.`);
}

const [scenario = "server", ip = "20.33.49.115", port = "31260", region = "westeurope"] = process.argv.slice(2);

switch (scenario) {
	case "missing":
		rmSync(file, { force: true });
		console.log(`Deleted ${file}`);
		break;
	case "stale":
		write({ ...status("in-game"), updatedAt: new Date(Date.now() - 60_000).toISOString() });
		console.log(`Wrote a stale ${file}`);
		break;
	case "unreadable":
		write("{ not json");
		console.log(`Wrote an invalid ${file}`);
		break;
	case "future":
		write({ ...status("in-game"), version: 2 });
		console.log(`Wrote a version 2 ${file}`);
		break;
	case "denied":
		live(() => ({ ...status("menu"), error: "capture-denied" }));
		break;
	case "closed":
	case "launching":
	case "menu":
		live(() => status(scenario));
		break;
	case "resolving":
		live(() => status("in-game", { host: "51.103.72.36" }));
		break;
	case "server":
		live(() => inGame(ip, port, region));
		break;
	case "demo": {
		const start = Date.now();
		const steps = [
			() => status("closed"),
			() => status("launching"),
			() => status("menu"),
			() => status("in-game", { host: "51.103.72.36" }),
			() => inGame("20.33.49.115", 31260, "westeurope"),
			() => status("in-game", { host: "52.157.10.4" }),
			() => inGame("40.74.21.9", 30418, "northeurope", new Date(start).toISOString()),
		];
		live(() => {
			const index = Math.floor((Date.now() - start) / 6_000) % steps.length;
			return steps[index]();
		});
		break;
	}
	default:
		console.error(`Unknown scenario "${scenario}". See the header of scripts/fake-server-status.mjs.`);
		process.exit(1);
}
