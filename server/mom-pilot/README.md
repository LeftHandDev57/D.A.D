# Private MyOpenMath staging pilot

Build the web app with `DAD_MOM_PILOT=1` and `VERSHION_POOL_URL` set to the pilot HTTPS origin. Use `<base href="/">` in the staged HTML if serving account deep links. The normal web transfer uses its existing bookmark workflow when the pilot flag is absent.

The VPS runs the pilot gateway on loopback behind Tailscale Serve. Configure `PILOT_ORIGIN`, `PILOT_TAILSCALE_LOGIN`, `PILOT_EMAIL`, `PILOT_API` (the private D.A.D. API), `PILOT_HELPER` and `PILOT_DATA`. Put the web build in `PILOT_DATA/web`. Give the gateway and browser helper the same randomly generated 24-byte hex secret, using `PILOT_DATA/helper-token` and `DAD_BROWSER_TOKENS`. The gateway checks the Tailscale login, verifies the D.A.D. access token against `/me`, and issues a short-lived single-use WebSocket ticket. Keep the gateway listener private so callers cannot set their own Tailscale identity header.

Use an isolated API database for staging. When bootstrapping a new pilot account, place its normal D.A.D. activation token in `PILOT_DATA/activation-token` with owner-only access. The private setup page consumes it when the teacher chooses a password. The D.A.D. Account screen handles subsequent sign-ins.

Run the browser helper in a NAS VM as a non-root user with Chrome sandboxing enabled and `DAD_BROWSER_MAX_SESSIONS=1`. The NAS relay restricts inbound traffic to the VPS and proxies outbound HTTPS to MyOpenMath. Set `PILOT_VPS_IP`, `PILOT_NAS_IP`, `PILOT_VM_IP` and `PILOT_BRIDGE_IP` for the relay. The browser should use the bridge proxy on port 18945. Package hosts can be added temporarily with `PILOT_PACKAGE_HOSTS` during provisioning.
