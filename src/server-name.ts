/**
 * Human-friendly labels for a Sea of Thieves server, which only has an address.
 */

/**
 * Words of the short names. NEVER reorder, remove or replace entries: players compare names to know whether they are on
 * the same server, so a given address must give the same name in every version of the plugin. Appending is not safe
 * either (it changes the modulo): the list is frozen.
 */
const WORDS = [
	"Kraken",
	"Requin",
	"Sirène",
	"Mouette",
	"Corsaire",
	"Pieuvre",
	"Baleine",
	"Méduse",
	"Ancre",
	"Boussole",
	"Canon",
	"Trésor",
	"Corail",
	"Tempête",
	"Lanterne",
	"Harpon",
	"Galion",
	"Sloop",
	"Brigantin",
	"Rhum",
	"Perle",
	"Écume",
	"Récif",
	"Vigie",
	"Sabre",
	"Crâne",
	"Corbeau",
	"Marée",
	"Phare",
	"Tortue",
	"Calmar",
	"Mégalo",
] as const;

/** FNV-1a, 32 bits: small, stable and well spread for short strings. */
function fnv1a(value: string): number {
	let hash = 0x811c9dc5;
	for (let i = 0; i < value.length; i++) {
		hash ^= value.charCodeAt(i);
		hash = Math.imul(hash, 0x01000193) >>> 0;
	}
	return hash;
}

/**
 * Short name derived from the server address, e.g. "Kraken-42": the same for everyone on the same server.
 */
export function serverShortName(ip: string, port: number): string {
	const hash = fnv1a(`${ip}:${port}`);
	const word = WORDS[hash % WORDS.length];
	const number = 10 + (Math.floor(hash / WORDS.length) % 90);
	return `${word}-${number}`;
}

/** Azure regions (as written by the helper) → city of the datacenter. */
const REGIONS: Record<string, string> = {
	westeurope: "Amsterdam",
	northeurope: "Dublin",
	francecentral: "Paris",
	francesouth: "Marseille",
	uksouth: "Londres",
	ukwest: "Cardiff",
	germanywestcentral: "Francfort",
	germanynorth: "Berlin",
	switzerlandnorth: "Zurich",
	swedencentral: "Gävle",
	norwayeast: "Oslo",
	polandcentral: "Varsovie",
	italynorth: "Milan",
	spaincentral: "Madrid",
	eastus: "Virginie",
	eastus2: "Virginie",
	centralus: "Iowa",
	northcentralus: "Illinois",
	southcentralus: "Texas",
	westcentralus: "Wyoming",
	westus: "Californie",
	westus2: "Washington",
	westus3: "Arizona",
	canadacentral: "Toronto",
	canadaeast: "Québec",
	brazilsouth: "São Paulo",
	mexicocentral: "Querétaro",
	australiaeast: "Sydney",
	australiasoutheast: "Melbourne",
	southeastasia: "Singapour",
	eastasia: "Hong Kong",
	japaneast: "Tokyo",
	japanwest: "Osaka",
	koreacentral: "Séoul",
	centralindia: "Pune",
	southindia: "Chennai",
	uaenorth: "Dubaï",
	southafricanorth: "Johannesburg",
};

/**
 * Readable name of an Azure region: the city of the datacenter, or the region code itself when unknown.
 */
export function regionLabel(region: string): string {
	return REGIONS[region.toLowerCase().replace(/[\s-]/g, "")] ?? region;
}
