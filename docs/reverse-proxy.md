# Reverse proxy

Monarch works behind nginx or similar. Forward `X-Forwarded-For` (used to find
agents' addresses) and `X-Forwarded-Proto` (for secure cookies), and disable
buffering for `/api/stream`:

```nginx
location / {
  proxy_pass http://127.0.0.1:8080;
  proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
  proxy_set_header X-Forwarded-Proto $scheme;
  proxy_buffering off;
}
```

Check-in pings (`/ping/<token>` and `/ping/k/<ping key>/<name>`) need no extra proxy settings, but must be
reachable by the jobs that send them, and must not sit behind a login in front
of Monarch: the token in the URL is the credential (unless `ping_auth = "basic"` is on, which adds HTTP basic auth: do not let the proxy strip the `Authorization` header). See [check-ins](checkins.md).

On NixOS, the module sets up an ACME-enabled nginx virtual host with these
settings:

```nix
services.monarch.nginx = {
  enable = true;
  domain = "monarch.example.com";
};
```
