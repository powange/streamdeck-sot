import { spawn } from "node:child_process";

import streamDeck, {
	action,
	type Action,
	type DidReceiveSettingsEvent,
	type KeyDownEvent,
	SingletonAction,
	type TitleParametersDidChangeEvent,
	type WillAppearEvent,
	type WillDisappearEvent,
} from "@elgato/streamdeck";

import { regionLabel, serverShortName } from "../server-name";
import { type ServerInfo, type ServerView, watchServerStatus } from "../server-status";
import { cleanTitle, COLORS, fitText, GRID, KEY_SIZE, keySvg, label, MIN_FONT_SIZE, place, text, toDataUrl } from "../svg";

/** Where the sot-server helper is downloaded from. */
export const HELPER_DOWNLOAD_URL = "https://github.com/powange/streamdeck-sot/releases";

/** Elements the key can show once the server is known, in display order. */
const ELEMENTS = ["name", "region", "address", "host", "duration"] as const;
type Element = (typeof ELEMENTS)[number];

/** Shown when the setting was never changed, as the property inspector does. */
const DEFAULT_ELEMENTS: ReadonlySet<Element> = new Set(["name", "region"]);

type ServerSettings = {
	showName?: boolean;
	showRegion?: boolean;
	showAddress?: boolean;
	showHost?: boolean;
	showDuration?: boolean;
};

const SETTING_OF: Record<Element, keyof ServerSettings> = {
	name: "showName",
	region: "showRegion",
	address: "showAddress",
	host: "showHost",
	duration: "showDuration",
};

/**
 * Server the player is connected to, read from the status file of the sot-server helper. Shows the elements chosen in
 * the settings (short name, region, address, host, time on the server). Press to copy the address, or to open the
 * download page when the helper is missing.
 */
@action({ UUID: "com.powange.seaofthieves.server" })
export class ServerAction extends SingletonAction<ServerSettings> {
	private readonly unsubscribes = new Map<string, () => void>();
	private readonly settings = new Map<string, ServerSettings>();
	private readonly titles = new Map<string, string | undefined>();
	/** Last image sent, per action: the file is read every 2 s, most reads change nothing. */
	private readonly images = new Map<string, string>();
	private view: ServerView | undefined;

	override onWillAppear(ev: WillAppearEvent<ServerSettings>): void {
		const { action } = ev;
		this.settings.set(action.id, ev.payload.settings);
		this.unsubscribes.get(action.id)?.();
		this.unsubscribes.set(
			action.id,
			watchServerStatus(async (view) => {
				this.view = view;
				await this.render(action);
			}),
		);
	}

	override onWillDisappear(ev: WillDisappearEvent<ServerSettings>): void {
		const id = ev.action.id;
		this.unsubscribes.get(id)?.();
		this.unsubscribes.delete(id);
		this.settings.delete(id);
		this.titles.delete(id);
		this.images.delete(id);
	}

	override async onDidReceiveSettings(ev: DidReceiveSettingsEvent<ServerSettings>): Promise<void> {
		this.settings.set(ev.action.id, ev.payload.settings);
		await this.render(ev.action);
	}

	override async onTitleParametersDidChange(ev: TitleParametersDidChangeEvent<ServerSettings>): Promise<void> {
		this.titles.set(ev.action.id, cleanTitle(ev.payload.title));
		await this.render(ev.action);
	}

	override async onKeyDown(ev: KeyDownEvent<ServerSettings>): Promise<void> {
		const view = this.view;
		if (!view) return;
		switch (view.kind) {
			case "missing":
			case "stale":
			case "unreadable":
			case "outdated-plugin":
			case "capture-denied":
				await streamDeck.system.openUrl(HELPER_DOWNLOAD_URL);
				return;
			case "server": {
				const copied = await copyToClipboard(`${view.ip}:${view.port}`);
				if (ev.action.isKey()) await (copied ? ev.action.showOk() : ev.action.showAlert());
				return;
			}
			default:
				return;
		}
	}

	private async render(action: Action<ServerSettings>): Promise<void> {
		if (!action.isKey() || !this.view) return;
		const image = toDataUrl(
			renderServerKey(this.view, enabledElements(this.settings.get(action.id) ?? {}), this.titles.get(action.id)),
		);
		if (this.images.get(action.id) === image) return;
		this.images.set(action.id, image);
		await action.setImage(image);
	}
}

function enabledElements(settings: ServerSettings): Element[] {
	return ELEMENTS.filter((element) => {
		const value = settings[SETTING_OF[element]];
		return value === undefined ? DEFAULT_ELEMENTS.has(element) : value === true;
	});
}

/**
 * Draws the key for a view of the status file.
 */
export function renderServerKey(view: ServerView, elements: Element[], title?: string, now: number = Date.now()): string {
	switch (view.kind) {
		case "missing":
			return statusKey("Helper", "non installé", COLORS.gold);
		case "stale":
			return statusKey("Helper", "arrêté", COLORS.danger);
		case "unreadable":
			return statusKey("Helper", "fichier illisible", COLORS.danger);
		case "outdated-plugin":
			return statusKey("Plugin", "à mettre à jour", COLORS.gold);
		case "capture-denied":
			return statusKey("Helper", "sans droits admin", COLORS.danger);
		case "closed":
			return statusKey("Jeu fermé", "Sea of Thieves", COLORS.muted);
		case "launching":
			return statusKey("Lancement…", "du jeu", COLORS.text);
		case "menu":
			return statusKey("Menu", "hors partie", COLORS.text);
		case "resolving":
			return statusKey("Recherche", "du serveur…", COLORS.teal);
		case "server":
			return serverKey(view, elements, title, now);
	}
}

/** Compass icon of the action, drawn around (0, 0). */
function compassIcon(color: string): string {
	return (
		`<circle r="24" fill="none" stroke="${color}" stroke-width="4"/>` +
		`<polygon points="0,-17 6,0 0,17 -6,0" fill="${COLORS.bone}"/>` +
		`<polygon points="0,-17 6,0 -6,0" fill="${COLORS.danger}"/>` +
		`<circle r="3" fill="${COLORS.ink}"/>`
	);
}

/** Key for every state but "on a known server": icon, main text, short label. */
function statusKey(value: string, caption: string, color: string): string {
	return keySvg(
		place(compassIcon(color === COLORS.text ? COLORS.teal : color), 72, GRID.iconY) +
			fitText(72, GRID.valueY, value, GRID.valueSize, color) +
			label(caption),
	);
}

type Line = { value: string; color: string; bold: boolean; primary: boolean };

/** Lines of one element. The address is split in two lines: "20.33.49.115:31260" does not fit one at a readable size. */
function elementLines(element: Element, server: ServerInfo, now: number): Line[] {
	switch (element) {
		case "name":
			return [{ value: serverShortName(server.ip, server.port), color: COLORS.text, bold: true, primary: true }];
		case "region":
			return server.region ? [{ value: regionLabel(server.region), color: COLORS.teal, bold: true, primary: false }] : [];
		case "address":
			return [
				{ value: server.ip, color: COLORS.text, bold: false, primary: false },
				{ value: `:${server.port}`, color: COLORS.muted, bold: false, primary: false },
			];
		case "host":
			return server.host ? [{ value: `hôte ${server.host}`, color: COLORS.muted, bold: false, primary: false }] : [];
		case "duration":
			return server.since !== undefined ? [{ value: formatDuration(now - server.since), color: COLORS.gold, bold: false, primary: false }] : [];
	}
}

/** Key of a known server: the chosen elements stacked and centred, larger when there are few of them. */
function serverKey(server: ServerInfo, elements: Element[], title: string | undefined, now: number): string {
	const lines: Line[] = [];
	if (title) lines.push({ value: title, color: COLORS.muted, bold: false, primary: false });
	for (const element of elements) lines.push(...elementLines(element, server, now));
	// Nothing chosen (or nothing known for the chosen elements): the name is always available.
	if (lines.length === (title ? 1 : 0)) lines.push(...elementLines("name", server, now));
	// A single line would look lost in the middle of the key: same layout as the other states, with the icon.
	if (lines.length === 1) {
		const [line] = lines;
		return keySvg(place(compassIcon(COLORS.teal), 72, GRID.iconY) + fitText(72, GRID.valueY, line.value, GRID.valueSize, line.color));
	}

	const base = [36, 30, 24, 21, 18, 16][Math.min(lines.length, 6) - 1];
	const sizes = lines.map((line) => fitLineSize(line.value, line.primary ? base + 4 : base, line.bold));
	const gap = lines.length > 4 ? 3 : 6;
	const height = sizes.reduce((sum, size) => sum + size, 0) + gap * (lines.length - 1);

	let top = (KEY_SIZE - height) / 2;
	let content = "";
	lines.forEach((line, index) => {
		const size = sizes[index];
		// Baseline at ~80 % of the line height: digits and capitals sit inside the line box.
		content += text(72, top + size * 0.8, line.value, size, line.color, line.bold ? "bold" : "normal");
		top += size + gap;
	});
	return keySvg(content);
}

/** Largest size (up to `max`) at which a line fits the key, never under the readable minimum. */
function fitLineSize(value: string, max: number, bold: boolean): number {
	const charWidth = bold ? 0.58 : 0.5;
	const fitting = Math.floor(132 / (Math.max(1, value.length) * charWidth));
	return Math.max(MIN_FONT_SIZE - 2, Math.min(max, fitting));
}

/** "42 s", "12 min", "1 h 05". The status file is read every 2 s, so the seconds tick by 2. */
function formatDuration(ms: number): string {
	const seconds = Math.floor(Math.max(0, ms) / 1000);
	if (seconds < 60) return `${seconds} s`;
	const minutes = Math.floor(seconds / 60);
	if (minutes < 60) return `${minutes} min`;
	return `${Math.floor(minutes / 60)} h ${String(minutes % 60).padStart(2, "0")}`;
}

/** Copies a text to the Windows clipboard with clip.exe. Resolves with whether it worked. */
function copyToClipboard(value: string): Promise<boolean> {
	if (process.platform !== "win32") return Promise.resolve(false);
	return new Promise((resolve) => {
		const child = spawn("clip.exe", [], { stdio: ["pipe", "ignore", "ignore"], windowsHide: true });
		child.on("error", (error) => {
			streamDeck.logger.warn(`Cannot copy to the clipboard: ${error.message}`);
			resolve(false);
		});
		child.on("close", (code) => resolve(code === 0));
		child.stdin.end(value);
	});
}
