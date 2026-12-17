#!/usr/bin/env node
// Downloads Microsoft's "Azure IP Ranges and Service Tags - Public Cloud" file and writes helper/azure-ranges.txt:
// one "a.b.c.d/len region" line per IPv4 prefix of the AzureCloud.<region> tags. build.rs embeds it in the helper,
// which uses it to tell the region of a server. Run before each release build (the file changes weekly).

import { writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const DETAILS_PAGE = "https://www.microsoft.com/en-us/download/details.aspx?id=56519";
const output = join(dirname(fileURLToPath(import.meta.url)), "..", "azure-ranges.txt");

const page = await (await fetch(DETAILS_PAGE, { headers: { "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" } })).text();
const url = page.match(/https:\/\/download\.microsoft\.com\/download\/[^"' ]+ServiceTags_Public_\d+\.json/)?.[0];
if (!url) throw new Error(`No ServiceTags_Public_*.json link found on ${DETAILS_PAGE}`);

const tags = await (await fetch(url)).json();
const lines = [];
for (const tag of tags.values) {
	if (!tag.name.startsWith("AzureCloud.")) continue;
	const region = tag.name.slice("AzureCloud.".length).toLowerCase();
	for (const prefix of tag.properties.addressPrefixes) {
		if (!prefix.includes(":")) lines.push(`${prefix} ${region}`);
	}
}
if (lines.length < 1000) throw new Error(`Only ${lines.length} prefixes in ${url}: format changed?`);
writeFileSync(output, `# ${url.split("/").pop()}\n${lines.join("\n")}\n`);
console.log(`${lines.length} prefixes from ${url} -> ${output}`);
