{ pkgs, rdp-use }:
let
  state = "/run/rdp-use-gnome-test";
  grd = "/var/lib/gnome-remote-desktop";
  target = "direct-rdp://127.0.0.1:3389";
  user = "rdp-test";
  configure = pkgs.writeShellApplication {
    name = "configure-gnome-remote-login-test";
    runtimeInputs = with pkgs; [ gnome-remote-desktop openssl jq util-linux ];
    text = ''
      umask 077
      install -d -m 0700 ${state}
      install -d -m 0700 -o gnome-remote-desktop -g gnome-remote-desktop ${grd}
      as_grd() { runuser -u gnome-remote-desktop -- "$@"; }
      as_grd openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=rdp-test \
        -keyout ${grd}/test.key -out ${grd}/test.crt >/dev/null 2>&1
      openssl x509 -in ${grd}/test.crt -outform DER | sha256sum | cut -d' ' -f1 > ${state}/fingerprint
      password=$(openssl rand -hex 24)
      printf '%s\n' "$password" | as_grd grdctl --system rdp set-credentials ${user} >/dev/null
      printf '%s' "$password" | jq -Rs '[{targetId: "${target}", user: "${user}", password: .}]' > ${state}/credentials.json
    '';
  };
  python = pkgs.python3.withPackages (ps: [ ps.pillow ]);
  probe = pkgs.writeText "probe-gnome-remote-login.py" ''
    import base64
    import io
    import json
    import pathlib
    import subprocess
    import time

    from PIL import Image

    with subprocess.Popen(
        ["${rdp-use}/bin/rdp-use", "mcp", "--no-autostart", "--state-dir", "${state}"],
        text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    ) as client:
        def call(name, **args):
            print(json.dumps({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": name, "arguments": {"targetId": "${target}", **args}},
            }), file=client.stdin, flush=True)
            return json.loads(client.stdout.readline())["result"]

        try:
            refused = call("session_open", user="${user}", tlsFingerprint="0" * 64)
            assert refused.get("isError") and "CERTIFICATE_MISMATCH" in refused["content"][0]["text"], refused
            fingerprint = pathlib.Path("${state}/fingerprint").read_text().strip()
            connected = call("session_open", user="${user}", width=800, height=600, tlsFingerprint=fingerprint)
            assert not connected.get("isError"), connected
            assert json.loads(connected["content"][0]["text"])["state"] == "connected"

            # The broker itself supplies no desktop. A nonblank frame must come from the redirected greeter.
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                result = call("desktop_observe")
                images = [item["data"] for item in result["content"] if item["type"] == "image"]
                if images:
                    with Image.open(io.BytesIO(base64.b64decode(images[0]))) as frame:
                        assert frame.size == (800, 600)
                        if frame.convert("RGB").getcolors(8) is None:
                            break
                time.sleep(0.25)
            else:
                raise AssertionError("the GNOME greeter did not render to the RDP framebuffer")
            assert not call("session_close").get("isError")
        finally:
            client.stdin.close()
  '';
in
{
  name = "rdp-use-gnome-remote-login";
  nodes.machine = { lib, ... }: {
    services.displayManager.gdm.enable = true;
    services.desktopManager.gnome.enable = true;
    services.gnome.gnome-remote-desktop.enable = true;
    security.polkit.extraConfig = ''
      polkit.addRule(function(action, subject) {
        if (action.id === "org.gnome.displaymanager.displayfactory.manage-user-displays" &&
            subject.user === "gnome-remote-desktop") {
          return polkit.Result.YES;
        }
      });
    '';
    environment.etc."gnome-remote-desktop/grd.conf".text = ''
      [RDP]
      enabled=true
      tls-cert=${grd}/test.crt
      tls-key=${grd}/test.key
    '';
    virtualisation = {
      memorySize = 3072;
      cores = 4;
      vlans = lib.mkForce [ ];
    };
    systemd.services.rdp-use-gnome-test = {
      environment.HOME = state;
      serviceConfig.ExecStart = ''
        ${rdp-use}/bin/rdp-use daemon --listen 127.0.0.1:7312 --state-dir ${state} --rdp-credentials-file ${state}/credentials.json
      '';
    };
  };
  testScript = ''
    from datetime import timedelta

    start_all()
    machine.wait_for_unit("display-manager.service")
    machine.succeed("${configure}/bin/configure-gnome-remote-login-test")
    machine.succeed("systemctl start gnome-remote-desktop.service")
    machine.wait_for_open_port(3389, addr="127.0.0.1", timeout=timedelta(seconds=20))
    machine.succeed("systemctl start rdp-use-gnome-test.service")
    machine.wait_for_file("${state}/daemon.json")
    machine.succeed("${python}/bin/python3 ${probe}")
  '';
}
