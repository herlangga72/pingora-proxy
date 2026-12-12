#!/usr/bin/env node
// Deploy public/ to Firebase Hosting using the Hosting REST API and a gcloud
// access token. Useful when the Firebase CLI is not logged in.
import { execFileSync } from "node:child_process";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { createHash } from "node:crypto";
import { gzipSync } from "node:zlib";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL(".", import.meta.url));
const projectId = process.argv[2] || "proctor-proxy";
const siteId = process.argv[3] || projectId;
const publicDir = join(root, "public");

const hosting = JSON.parse(readFileSync(join(root, "firebase.json"), "utf8")).hosting;
const token = execFileSync("gcloud", ["auth", "print-access-token"], { encoding: "utf8" }).trim();

const base = "https://firebasehosting.googleapis.com/v1beta1";
const commonHeaders = {
  Authorization: `Bearer ${token}`,
  "Content-Type": "application/json",
  "x-goog-user-project": projectId,
};

async function api(method, path, body) {
  const res = await fetch(base + path, {
    method,
    headers: commonHeaders,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text();
  if (!res.ok) {
    throw new Error(`${method} ${path} -> ${res.status}\n${text}`);
  }
  return text ? JSON.parse(text) : {};
}

function walk(dir) {
  const out = [];
  for (const name of readdirSync(dir)) {
    const full = join(dir, name);
    if (statSync(full).isDirectory()) out.push(...walk(full));
    else out.push(full);
  }
  return out;
}

function convertConfig() {
  const config = {};
  if (hosting.headers) {
    config.headers = hosting.headers.map((h) => {
      const headers = {};
      for (const { key, value } of h.headers || []) headers[key] = value;
      return { glob: h.source, headers };
    });
  }
  for (const k of ["cleanUrls", "appAssociation", "i18n"]) {
    if (hosting[k] !== undefined) config[k] = hosting[k];
  }
  if (hosting.trailingSlash !== undefined) {
    config.trailingSlashBehavior = hosting.trailingSlash ? "ADD" : "REMOVE";
  }
  return config;
}

const files = walk(publicDir);
const hashes = {};
const contents = {};
for (const file of files) {
  const rel = "/" + relative(publicDir, file).split("\\").join("/");
  const gz = gzipSync(readFileSync(file), { level: 9 });
  const hash = createHash("sha256").update(gz).digest("hex");
  hashes[rel] = hash;
  contents[hash] = gz;
}

console.log(`project ${projectId}, site ${siteId}, ${files.length} files`);

const versionName = (
  await api("POST", `/projects/-/sites/${siteId}/versions`, { config: convertConfig() })
).name;
const versionId = versionName.split("/").pop();
console.log("version", versionId);

const populate = await api("POST", `/projects/-/sites/${siteId}/versions/${versionId}:populateFiles`, {
  files: hashes,
});
console.log("upload url", populate.uploadUrl);

for (const hash of populate.uploadRequiredHashes || []) {
  const res = await fetch(`${populate.uploadUrl}/${hash}`, {
    method: "POST",
    headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/octet-stream" },
    body: contents[hash],
  });
  if (!res.ok) throw new Error(`upload ${hash} -> ${res.status} ${await res.text()}`);
  console.log("uploaded", hash.slice(0, 12));
}

await api("PATCH", `/projects/-/sites/${siteId}/versions/${versionId}?updateMask=status,config`, {
  status: "FINALIZED",
  config: convertConfig(),
});
console.log("finalized");

const release = await api(
  "POST",
  `/projects/-/sites/${siteId}/channels/live/releases?versionName=${encodeURIComponent(versionName)}`,
  { message: `deploy ${new Date().toISOString()}` }
);
console.log("released", release.name);
console.log(`live at https://${siteId}.web.app`);
