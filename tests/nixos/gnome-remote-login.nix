{ pkgs, rdp-use }:
let
  state = "/run/rdp-use-gnome-test";
  grd = "/var/lib/gnome-remote-desktop";
  target = "direct-rdp://127.0.0.1:3389";
  user = "rdp-test";
  # Fills the desktop of the guest user, and nothing on the login screen has it.
  background = "#00c040";
  configure = pkgs.writeShellApplication {
    name = "configure-gnome-remote-login-test";
    runtimeInputs = with pkgs; [ gnome-remote-desktop openssl jq util-linux shadow ];
    text = ''
      umask 077
      install -d -m 0700 ${state}
      install -d -m 0700 -o gnome-remote-desktop -g gnome-remote-desktop ${grd}
      as_grd() { runuser -u gnome-remote-desktop -- "$@"; }
      as_grd openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=rdp-test \
        -keyout ${grd}/test.key -out ${grd}/test.crt >/dev/null 2>&1
      openssl x509 -in ${grd}/test.crt -outform DER | sha256sum | cut -d' ' -f1 > ${state}/fingerprint
      password=$(openssl rand -hex 24)
      login=$(openssl rand -hex 24)
      printf '%s\n' "$password" | as_grd grdctl --system rdp set-credentials ${user} >/dev/null
      printf 'alice:%s\n' "$login" | chpasswd
      printf '%s\n%s' "$password" "$login" |
        jq -Rs 'split("\n") | [{targetId: "${target}", user: "${user}", password: .[0], secrets: {login: .[1]}}]' \
        > ${state}/credentials.json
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

    from PIL import Image, ImageChops, ImageColor

    background = ImageColor.getrgb("${background}")
    credentials = json.loads(pathlib.Path("${state}/credentials.json").read_text())[0]
    answers = []

    with subprocess.Popen(
        ["${rdp-use}/bin/rdp-use", "mcp", "--no-autostart", "--state-dir", "${state}"],
        text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    ) as client:
        def call(name, **args):
            print(json.dumps({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": name, "arguments": {"targetId": "${target}", **args}},
            }), file=client.stdin, flush=True)
            answers.append(client.stdout.readline())
            return json.loads(answers[-1])["result"]

        def observe():
            result = call("desktop_observe")
            assert not result.get("isError"), result
            images = [item["data"] for item in result["content"] if item["type"] == "image"]
            frame = Image.open(io.BytesIO(base64.b64decode(images[0]))).convert("RGB")
            assert frame.size == (800, 600)
            return json.loads(result["content"][0]["text"]), frame

        def wait_for(what, shown, seconds):
            deadline = time.monotonic() + seconds
            while time.monotonic() < deadline:
                observation, frame = observe()
                if shown(frame):
                    return observation
                time.sleep(0.5)
            frame.save("${state}/last-frame.png")
            raise AssertionError(what)

        def wait_until_still():
            """The login screen animates, and ignores keys until it is done."""
            deadline = time.monotonic() + 60
            _, before = observe()
            while time.monotonic() < deadline:
                time.sleep(2)
                _, frame = observe()
                box = ImageChops.difference(before, frame).point(lambda value: 255 * (value > 24)).getbbox()
                # A blinking text cursor may remain.
                if box is None or box[2] - box[0] < 8:
                    return
                before = frame
            raise AssertionError("the login screen did not come to rest")

        def send(*actions):
            observation, _ = observe()
            result = call("desktop_input", observationId=observation["observationId"],
                          generation=observation["generation"], actions=list(actions))
            assert json.loads(result["content"][0]["text"])["outcome"] == "completed", result

        def shows_desktop(frame):
            near = sum(
                all(abs(a - b) < 24 for a, b in zip(pixel, background))
                for pixel in frame.resize((80, 60)).get_flattened_data()
            )
            return near > 80 * 60 // 10

        try:
            refused = call("session_open", user="${user}", tlsFingerprint="0" * 64)
            assert refused.get("isError") and "CERTIFICATE_MISMATCH" in refused["content"][0]["text"], refused
            fingerprint = pathlib.Path("${state}/fingerprint").read_text().strip()
            refused = call("session_open", user="${user}", tlsFingerprint=fingerprint)
            assert refused.get("isError") and "CERTIFICATE_UNCONFIRMED" in refused["content"][0]["text"], refused
            pathlib.Path("${state}/credentials.json").write_text(
                json.dumps([{**credentials, "tlsFingerprint": fingerprint}]))
            connected = call("session_open", user="${user}", width=800, height=600)
            assert not connected.get("isError"), connected
            assert json.loads(connected["content"][0]["text"])["state"] == "connected"

            # The broker itself supplies no desktop. A nonblank frame must come from the redirected greeter.
            greeter = wait_for("the GNOME greeter did not render",
                               lambda frame: frame.getcolors(8) is None, 180)
            wait_until_still()
            send({"type": "key", "key": "Enter"}, {"type": "wait", "ms": 1000})
            wait_until_still()
            send({"type": "type_secret", "name": "login"}, {"type": "key", "key": "Enter"})

            desktop = wait_for("the guest user's desktop did not appear after the login", shows_desktop, 180)
            time.sleep(5)
            later, frame = observe()
            assert shows_desktop(frame)
            assert greeter["generation"] == desktop["generation"] == later["generation"], "the session reconnected"
            assert not call("session_close").get("isError")
        finally:
            client.stdin.close()

    recordings = pathlib.Path("${state}/recordings")
    log = b"".join(path.read_bytes() for path in recordings.rglob("*.jsonl")).decode()
    assert '"type_secret"' in log
    journal = subprocess.run(["${pkgs.systemd}/bin/journalctl", "--no-pager", "--output=cat"],
                             capture_output=True, text=True, check=True).stdout
    for secret in (credentials["password"], credentials["secrets"]["login"]):
        for place, text in (("recording", log), ("journal", journal), ("answer", "".join(answers))):
            assert secret not in text, f"a {place} contains a secret"
  '';
in
{
  name = "rdp-use-gnome-remote-login";
  nodes.machine = { lib, ... }: {
    services.displayManager.gdm.enable = true;
    services.desktopManager.gnome = {
      enable = true;
      extraGSettingsOverrides = ''
        [org.gnome.desktop.background]
        picture-options='none'
        primary-color='${background}'
        color-shading-type='solid'
      '';
    };
    services.gnome.gnome-remote-desktop.enable = true;
    services.gnome.gnome-initial-setup.enable = false;
    services.gnome.core-apps.enable = false;
    environment.gnome.excludePackages = [ pkgs.gnome-tour ];
    users.users.alice.isNormalUser = true;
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
        ${rdp-use}/bin/rdp-use daemon --listen 127.0.0.1:7312 --state-dir ${state} --recording full --rdp-credentials-file ${state}/credentials.json
      '';
    };
  };
  testScript = ''
    from datetime import timedelta

    start_all()
    machine.wait_for_unit("display-manager.service")
    machine.succeed("${configure}/bin/configure-gnome-remote-login-test")
    machine.succeed("systemctl start gnome-remote-desktop.service")
    machine.wait_for_open_port(3389, addr="127.0.0.1", timeout=timedelta(seconds=120))
    machine.succeed("systemctl start rdp-use-gnome-test.service")
    machine.wait_for_file("${state}/daemon.json")
    status, output = machine.execute("${python}/bin/python3 ${probe} 2>&1")
    if status != 0:
        if machine.execute("test -e ${state}/last-frame.png")[0] == 0:
            machine.copy_from_machine("${state}/last-frame.png")
        raise Exception(output)
    machine.succeed("loginctl list-sessions --no-legend | grep alice")
  '';
}
