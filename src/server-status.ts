import { readFile } from "node:fs/promises";
import { join } from "node:path";

/**
 * Reads the status file written by the sot-server helper (a separate program, installed by the player, that watches the
 * game's network traffic to find the server it is connected to). The file is the whole contract between the helper and
 * the plugin, so its format is versioned: see {@link StatusFileV1}.
 */

/** Format version this plugin understands. A newer helper writes a higher number. */
export const STATUS_VERSION = 1;

/** The helper refreshes `updatedAt` at least every 5 s; older than this, it is considered stopped. */
const STALE_MS = 15_000;

/** How often the file is read while a key needs it. */
const POLL_MS = 2_000;

/**
 * Status file, version 1. Written atomically (temporary file + rename) by the helper at
 * `%LOCALAPPDATA%\sot-server\status.json`.
 */
export type StatusFileV1 = {
	version: 1;
	/** ISO date of the last write; refreshed at least every 5 s while the helper runs, even with nothing new. */
	updatedAt: string;
	/** State of the game: not running, started without network sockets yet, in the menus, or in a game. */
	game: "closed" | "launching" | "menu" | "in-game";
	/** Address of the busy gameplay host (in game only). Shared by several servers: not an identity, debug info. */
	host?: string | null;
	/** Server identity (in game only, once resolved, which takes 10-20 s after joining). */
	server?: {
		ip: string;
		port: number;
		/** ISO date the player joined this server. */
		since?: string | null;
		/** Azure region code of the server, e.g. "westeurope", when known. */
		region?: string | null;
	} | null;
	/** Set when the helper cannot capture: "capture-denied" (it runs without administrator rights). */
	error?: string;
};

export type ServerInfo = {
	ip: string;
	port: number;
	/** Time (ms) the player joined this server. */
	since?: number;
	region?: string;
	host?: string;
};

/** What the plugin makes of the status file. */
export type ServerView =
	| { kind: "missing" }
	| { kind: "unreadable" }
	| { kind: "stale" }
	| { kind: "outdated-plugin" }
	| { kind: "capture-denied" }
	| { kind: "closed" }
	| { kind: "launching" }
	| { kind: "menu" }
	| { kind: "resolving"; host?: string }
	| ({ kind: "server" } & ServerInfo);

/** Location of the status file. */
export function statusFilePath(): string {
	const base = process.env.LOCALAPPDATA ?? join(process.env.USERPROFILE ?? ".", "AppData", "Local");
	return join(base, "sot-server", "status.json");
}

/**
 * Interprets the content of the status file at time `now`. Pure, so the format handling stays easy to check.
 */
export function parseStatus(content: string, now: number = Date.now()): ServerView {
	let data: unknown;
	try {
		data = JSON.parse(content);
	} catch {
		return { kind: "unreadable" };
	}
	if (typeof data !== "object" || data === null) return { kind: "unreadable" };

	const file = data as Partial<StatusFileV1> & { version?: unknown };
	if (typeof file.version === "number" && file.version > STATUS_VERSION) return { kind: "outdated-plugin" };
	if (file.version !== STATUS_VERSION) return { kind: "unreadable" };

	const updatedAt = Date.parse(file.updatedAt ?? "");
	if (!Number.isFinite(updatedAt)) return { kind: "unreadable" };
	if (now - updatedAt > STALE_MS) return { kind: "stale" };
	if (file.error === "capture-denied") return { kind: "capture-denied" };

	const host = nonEmpty(file.host);
	switch (file.game) {
		case "closed":
			return { kind: "closed" };
		case "launching":
			return { kind: "launching" };
		case "menu":
			return { kind: "menu" };
		case "in-game": {
			const server = file.server;
			const ip = nonEmpty(server?.ip);
			const port = Number(server?.port);
			if (!server || !ip || !Number.isInteger(port) || port <= 0 || port > 65535) {
				return { kind: "resolving", host };
			}
			const since = Date.parse(server.since ?? "");
			return {
				kind: "server",
				ip,
				port,
				since: Number.isFinite(since) ? since : undefined,
				region: nonEmpty(server.region),
				host,
			};
		}
		default:
			return { kind: "unreadable" };
	}
}

function nonEmpty(value: unknown): string | undefined {
	return typeof value === "string" && value.trim() !== "" ? value.trim() : undefined;
}

async function readStatus(previous: ServerView | undefined): Promise<ServerView> {
	let content: string;
	try {
		content = await readFile(statusFilePath(), "utf8");
	} catch (error) {
		if ((error as NodeJS.ErrnoException).code === "ENOENT") return { kind: "missing" };
		// Momentary sharing violation while the helper replaces the file: keep what was shown.
		return previous ?? { kind: "unreadable" };
	}
	const view = parseStatus(content);
	// A half-written file (should not happen with an atomic write) is not worth a flicker either.
	return view.kind === "unreadable" && previous ? previous : view;
}

type Listener = (view: ServerView) => void | Promise<void>;

const listeners = new Set<Listener>();
let timer: ReturnType<typeof setInterval> | undefined;
let last: ServerView | undefined;

async function poll(): Promise<void> {
	last = await readStatus(last);
	for (const listener of listeners) await listener(last);
}

/**
 * Calls `listener` with the current view, then after each read of the status file (every 2 s), as long as it is
 * subscribed. The file is only read while at least one listener is subscribed. Returns the unsubscribe function.
 */
export function watchServerStatus(listener: Listener): () => void {
	listeners.add(listener);
	if (last) void listener(last);
	if (timer === undefined) {
		void poll();
		timer = setInterval(() => void poll(), POLL_MS);
	}
	return () => {
		listeners.delete(listener);
		if (listeners.size === 0 && timer !== undefined) {
			clearInterval(timer);
			timer = undefined;
			last = undefined;
		}
	};
}
