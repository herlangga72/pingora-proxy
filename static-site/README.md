# Static Site on Firebase Hosting

Minimal static web app (`public/`) deployed to Firebase Hosting.

Live now: **https://proctor-proxy.web.app**

Firebase/GCP project: `proctor-proxy` (created with `gcloud`).

## Files

| Path | Purpose |
| --- | --- |
| `public/` | Everything served to browsers |
| `firebase.json` | Hosting config: public dir, clean URLs, cache and security headers |
| `.firebaserc` | Default Firebase project id (`proctor-proxy`) |
| `deploy.sh` | Deploy with the Firebase CLI, or REST API fallback via gcloud |
| `deploy-api.mjs` | Deploy directly through the Hosting REST API |
| `package.json` | Local `firebase-tools` and npm scripts |

## Deploy

From this folder:

```bash
./deploy.sh                 # default project from .firebaserc
./deploy.sh other-project   # deploy to a specific project
```

`deploy.sh` uses the Firebase CLI when it is logged in. Otherwise it deploys
through the Hosting REST API using the current `gcloud` access token, so a
Firebase CLI login is optional.

Manual REST deploy:

```bash
node deploy-api.mjs proctor-proxy
```

## gcloud setup (already done)

```bash
gcloud projects create proctor-proxy --name="Proctor Proxy"
gcloud config set project proctor-proxy
gcloud services enable firebase.googleapis.com firebasehosting.googleapis.com
# add Firebase resources (REST, one time):
# POST https://firebase.googleapis.com/v1beta1/projects/proctor-proxy:addFirebase
```

The Hosting REST fallback needs an authenticated `gcloud` session and the
`serviceusage.serviceUsageConsumer` role on the project:

```bash
gcloud auth login
gcloud projects add-iam-policy-binding proctor-proxy \
  --member="user:$(gcloud config get-value account)" \
  --role="roles/serviceusage.serviceUsageConsumer"
```

## Local preview

```bash
python3 -m http.server 8080 --directory public
```

Or use the Firebase emulator (`npm run serve`), which requires Java.

## Firebase CLI login (optional)

```bash
npm install
npx firebase login
```

## Notes

- `cleanUrls` lets `/about.html` be reached as `/about`.
- `404.html` is used automatically for missing paths.
- Static assets are cached for 7 days; bump the header in `firebase.json` or
  use hashed file names when updating them.
- Custom domain: Firebase console -> Hosting -> Add custom domain, then point
  the DNS records Firebase shows you.
