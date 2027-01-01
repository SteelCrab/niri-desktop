"""와이파이와 블루투스: 상태 읽기, 켜고 끄기, 연결하기. 제어센터(niri-control)가 쓴다.

모두 시스템 D-Bus로 NetworkManager와 BlueZ에 묻는다. 오래 걸릴 수 있으니 화면을 그리는 쓰레드에서
부르지 않는다. 암호는 D-Bus로만 넘긴다. 명령줄에 쓰면 다른 사용자가 볼 수 있다.
"""
import glob, time
from gi.repository import Gio, GLib

NM, ROOT, BLUEZ = "org.freedesktop.NetworkManager", "/org/freedesktop/NetworkManager", "org.bluez"
DEV, AP, ACTIVE = NM + ".Device", NM + ".AccessPoint", NM + ".Connection.Active"
AGENT = "/niri/control/agent"
lines = []
ssids = {}   # 저장된 연결 -> (와이파이 이름, 마지막에 쓴 때). 다시 묻지 않게 기억한다


class Failed(Exception):
    """화면에 보여 줄 까닭. secret이면 암호를 다시 물어야 한다."""
    def __init__(self, words, secret=False):
        super().__init__(words)
        self.secret = secret


def bus():
    """연결 하나를 계속 붙들고 쓴다. 놓으면 바로 끊겨서, BlueZ가 새 기기 찾기를 멈추고 번호를 물을 곳을 잃는다."""
    if not lines or lines[0].is_closed():
        lines[:] = [Gio.bus_get_sync(Gio.BusType.SYSTEM)]
        lines[0].set_exit_on_close(False)
    return lines[0]


def call(name, path, interface, method, args=None, wait=3000):
    return bus().call_sync(name, path, interface, method, args, None, Gio.DBusCallFlags.NONE, wait, None)


def objects(name, path):
    try:
        return call(name, path, "org.freedesktop.DBus.ObjectManager", "GetManagedObjects").unpack()[0]
    except GLib.Error:
        return None


def put(name, path, interface, key, value):
    call(name, path, "org.freedesktop.DBus.Properties", "Set", GLib.Variant("(ssv)", (interface, key, value)))


def explain(e, words):
    """D-Bus 오류를 사람 말로."""
    kind = Gio.DBusError.get_remote_error(e) or ""
    if any(x in kind for x in ("PermissionDenied", "NotAuthorized", "AccessDenied")):
        return "이 접속에서는 바꿀 수 없습니다"
    if kind.endswith("Blocked"):
        return "비행기 모드로 막혀 있습니다"
    return words


# ---- 네트워크 ---------------------------------------------------------------
def text_of(raw):
    for code in ("utf-8", "cp949"):   # 옛 공유기는 이름을 EUC-KR로 보낸다
        try:
            return bytes(raw).decode(code).strip("\0")
        except UnicodeDecodeError:
            pass
    return bytes(raw).decode("utf-8", "replace").strip("\0")


def name_of(ap):
    return text_of(ap["Ssid"])


def lock_of(ap):
    """open 암호 없음, key 암호, office 회사/학교 계정, old WEP."""
    how = ap["WpaFlags"] | ap["RsnFlags"]
    return "office" if how & 0x2200 and not how & 0x500 else "key" if how & 0x500 else "old" if ap["Flags"] & 1 and not how else "open"


def has_chip():
    """와이파이 칩은 꽂혀 있는데 장치로는 안 보이는가 (칩이 멈췄거나 드라이버가 없다)."""
    for path in glob.glob("/sys/bus/pci/devices/*/class"):
        try:
            with open(path) as f:
                if f.read().startswith("0x0280"):
                    return True
        except OSError:
            pass
    return False


def read_net(full=False):
    """(유선, 와이파이). 없는 것은 None. full이면 둘레의 와이파이 목록까지."""
    things = objects(NM, "/org/freedesktop")
    if not things or NM not in things.get(ROOT, {}):
        return None, None
    top, wired, wifi = things[ROOT][NM], None, None
    for path, sides in things.items():
        d = sides.get(DEV)
        if not d or not d.get("Real", True):
            continue
        if d["DeviceType"] == 1:
            ip = things.get(d["Ip4Config"], {}).get(NM + ".IP4Config", {}).get("AddressData", [])
            if not wired or d["State"] == 100:
                wired = {"on": d["State"] == 100, "detail": ip[0]["address"] if ip else "연결 안 됨"}
        elif d["DeviceType"] == 2 and not wifi:
            radio = sides[DEV + ".Wireless"]
            now = things.get(radio["ActiveAccessPoint"], {}).get(AP)
            wifi = {"there": True, "on": top["WirelessEnabled"] and top["WirelessHardwareEnabled"], "blocked": not top["WirelessHardwareEnabled"], "device": path,
                    "busy": 40 <= d["State"] < 100, "name": name_of(now) if now and d["State"] == 100 else "", "strength": now["Strength"] if now else 0, "all": []}
            if full and wifi["on"]:
                wifi["all"] = around(things, radio["AccessPoints"], wifi["name"])
    if not wifi and has_chip():
        wifi = {"there": False, "on": False, "blocked": False, "busy": False, "name": "", "strength": 0, "all": []}
    return wired, wifi


def around(things, paths, now):
    """둘레의 와이파이. 이름이 같은 것은 가장 센 것 하나만. 연결된 것, 저장된 것, 센 것 순서."""
    saved, newest = {}, {}
    for path, sides in things.items():
        c = sides.get(NM + ".Settings.Connection")
        if c is not None:
            key = path, c.get("Filename"), c.get("VersionId")   # NetworkManager가 다시 시작하면 같은 경로가 다른 연결이 된다
            if key not in ssids:
                try:
                    s = call(NM, path, NM + ".Settings.Connection", "GetSettings").unpack()[0]
                    ssids[key] = text_of(s.get("802-11-wireless", {}).get("ssid", ())), s.get("connection", {}).get("timestamp", 0)
                except GLib.Error:
                    continue
            name, when = ssids[key]
            if name and when > newest.get(name, -1):   # 같은 이름이 둘이면 마지막에 쓴 것
                saved[name], newest[name] = path, when
    best = {}
    for path in paths:
        ap = things.get(path, {}).get(AP)
        name = name_of(ap) if ap else ""
        if name and (name not in best or ap["Strength"] > best[name]["strength"]):
            best[name] = {"name": name, "path": path, "strength": ap["Strength"], "lock": lock_of(ap), "saved": saved.get(name), "now": name == now, "ssid": bytes(ap["Ssid"])}
    return sorted(best.values(), key=lambda n: (not n["now"], not n["saved"], -(n["strength"] // 20), n["name"]))


def set_wifi(on):
    try:
        put(NM, ROOT, NM, "WirelessEnabled", GLib.Variant("b", on))
    except GLib.Error as e:
        raise Failed(explain(e, "바꾸지 못했습니다")) from None


def scan(device):
    try:
        call(NM, device, DEV + ".Wireless", "RequestScan", GLib.Variant("(a{sv})", ({},)))
    except GLib.Error:   # 방금 찾았으면 거절한다
        pass


def part(device):
    try:
        call(NM, device, DEV, "Disconnect")
    except GLib.Error as e:
        raise Failed(explain(e, "끊지 못했습니다")) from None


def with_secret(path, secret):
    """저장된 연결의 암호만 바꾼다. 나머지 설정은 종류까지 그대로 둔다."""
    whole, new = call(NM, path, NM + ".Settings.Connection", "GetSettings").get_child_value(0), {}
    for i in range(whole.n_children()):
        part_, inner = whole.get_child_value(i), {}
        for j in range(part_.get_child_value(1).n_children()):
            pair = part_.get_child_value(1).get_child_value(j)
            inner[pair.get_child_value(0).get_string()] = pair.get_child_value(1).get_variant()
        new[part_.get_child_value(0).get_string()] = inner
    new.setdefault("802-11-wireless-security", {})["psk"] = GLib.Variant("s", secret)
    call(NM, path, NM + ".Settings.Connection", "Update", GLib.Variant("(a{sa{sv}})", (new,)))


def join(device, net, secret=None, wait=35):
    """와이파이에 연결하고, 될 때까지 기다린다. 안 되면 Failed."""
    reasons, line = [], bus()   # 안 된 까닭은 1000분의 1초쯤만 보이므로 신호로 받아 둔다
    ear = line.signal_subscribe(NM, DEV, "StateChanged", device, None, Gio.DBusSignalFlags.NONE, lambda *a: reasons.append(a[5].unpack()[2]))
    try:
        join_(device, net, secret, wait, reasons)
    finally:
        line.signal_unsubscribe(ear)


def join_(device, net, secret, wait, reasons):
    added, wrong = None, Failed("암호가 맞지 않습니다", True)
    try:
        if net["saved"]:
            if secret:
                with_secret(net["saved"], secret)
            active = call(NM, ROOT, NM, "ActivateConnection", GLib.Variant("(ooo)", (net["saved"], device, net["path"]))).unpack()[0]
        else:
            new = {"connection": {"id": GLib.Variant("s", net["name"])}, "802-11-wireless": {"ssid": GLib.Variant("ay", net["ssid"])}}
            if secret:   # 암호 방식(WPA2, WPA3)은 NetworkManager가 공유기를 보고 채운다
                new["802-11-wireless-security"] = {"psk": GLib.Variant("s", secret)}
            added, active = call(NM, ROOT, NM, "AddAndActivateConnection", GLib.Variant("(a{sa{sv}}oo)", (new, device, net["path"])), 10000).unpack()
    except GLib.Error as e:
        if secret and "InvalidProperty" in (Gio.DBusError.get_remote_error(e) or ""):   # 여덟 자보다 짧다
            raise wrong from None
        raise Failed(explain(e, "연결하지 못했습니다")) from None
    end, why = time.monotonic() + wait, 0
    while time.monotonic() < end:
        time.sleep(.3)
        things = objects(NM, "/org/freedesktop") or {}
        state = things.get(active, {}).get(ACTIVE, {}).get("State", 4)
        why = things.get(device, {}).get(DEV, {}).get("StateReason", (0, why))[1] or why
        if state == 2:
            return
        if state == 4:
            time.sleep(.2)   # 신호가 마저 올 때까지
            break
    why = next((r for r in reversed(reasons) if r), why)
    if added:   # 틀린 암호를 저장해 두지 않는다
        try:
            call(NM, added, NM + ".Settings.Connection", "Delete")
        except GLib.Error:
            pass
    if net["lock"] == "key" and why in (7, 8, 9, 10, 11):
        raise wrong
    raise Failed("신호를 찾지 못했습니다" if why == 53 else "연결하지 못했습니다")


# ---- 블루투스 ---------------------------------------------------------------
def read_blue():
    """블루투스 장치가 없으면 None."""
    if not glob.glob("/sys/class/bluetooth/hci*"):
        return None
    things = objects(BLUEZ, "/") or {}
    home = next((p for p, i in things.items() if BLUEZ + ".Adapter1" in i), None)
    if not home:
        return {"there": False, "on": False, "all": []}
    found = []
    for path, sides in things.items():
        d = sides.get(BLUEZ + ".Device1")
        if d and d.get("Adapter") == home and (d["Paired"] or d["Connected"] or d.get("Name")):   # 이름 없는 신호는 고를 수가 없다
            found.append({"path": path, "name": d["Alias"], "icon": d.get("Icon", ""), "paired": d["Paired"], "on": d["Connected"],
                          "battery": sides.get(BLUEZ + ".Battery1", {}).get("Percentage"), "near": d.get("RSSI", -200)})
    found.sort(key=lambda d: (not d["on"], not d["paired"], -(d["near"] // 12), d["name"]))
    a = things[home][BLUEZ + ".Adapter1"]
    return {"there": True, "on": a["Powered"], "path": home, "all": found if a["Powered"] else []}


def set_blue(home, on):
    try:
        put(BLUEZ, home, BLUEZ + ".Adapter1", "Powered", GLib.Variant("b", on))
    except GLib.Error as e:
        raise Failed(explain(e, "바꾸지 못했습니다")) from None


def look(home, on):
    """새 기기 찾기. 목록을 보고 있는 동안에만 켠다."""
    try:
        call(BLUEZ, home, BLUEZ + ".Adapter1", "StartDiscovery" if on else "StopDiscovery")
    except GLib.Error:
        pass


def tie(path, paired):
    """기기에 연결한다. 처음이면 먼저 짝을 짓는다. 안 되면 Failed."""
    device = BLUEZ + ".Device1"
    try:
        if not paired:
            call(BLUEZ, path, device, "Pair", None, 70000)
            put(BLUEZ, path, device, "Trusted", GLib.Variant("b", True))   # 다음부터는 켜기만 하면 붙는다
        call(BLUEZ, path, device, "Connect", None, 30000)
    except GLib.Error as e:
        kind = (Gio.DBusError.get_remote_error(e) or "").rsplit(".", 1)[-1]
        if kind == "AlreadyConnected":
            return
        raise Failed(explain(e, "기기를 켜고 가까이 두세요" if paired else "연결하지 못했습니다")) from None


def untie(path):
    try:
        call(BLUEZ, path, BLUEZ + ".Device1", "Disconnect", None, 10000)
    except GLib.Error as e:
        raise Failed(explain(e, "끊지 못했습니다")) from None


def forget(home, path):
    try:
        call(BLUEZ, home, BLUEZ + ".Adapter1", "RemoveDevice", GLib.Variant("(o)", (path,)))
    except GLib.Error as e:
        raise Failed(explain(e, "지우지 못했습니다")) from None


class Agent:
    """짝을 지을 때 BlueZ가 묻는 것에 답한다. 우리가 시작한 짝짓기에만 쓰인다.

    show(번호, 답)을 부른다. 답은 함수이고 답(True)나 답(False)로 대답한다. 번호를 보여 주기만 하면 되는 때에는
    답이 None이다. 물을 것이 없어지면 show(None, None)."""
    XML = """<node><interface name="org.bluez.Agent1"><method name="Release"/><method name="Cancel"/>
<method name="RequestPinCode"><arg type="o" direction="in"/><arg type="s" direction="out"/></method>
<method name="DisplayPinCode"><arg type="o" direction="in"/><arg type="s" direction="in"/></method>
<method name="RequestPasskey"><arg type="o" direction="in"/><arg type="u" direction="out"/></method>
<method name="DisplayPasskey"><arg type="o" direction="in"/><arg type="u" direction="in"/><arg type="q" direction="in"/></method>
<method name="RequestConfirmation"><arg type="o" direction="in"/><arg type="u" direction="in"/></method>
<method name="RequestAuthorization"><arg type="o" direction="in"/></method>
<method name="AuthorizeService"><arg type="o" direction="in"/><arg type="s" direction="in"/></method></interface></node>"""

    def __init__(self, show):
        self.show, self.waiting, self.refused = show, None, False   # refused: 사람이 취소를 눌렀다
        bus().register_object(AGENT, Gio.DBusNodeInfo.new_for_xml(self.XML).interfaces[0], self.asked, None, None)

    def register(self):
        """BlueZ가 다시 시작했을 수 있으니 짝을 지을 때마다 알린다."""
        try:
            call(BLUEZ, "/org/bluez", BLUEZ + ".AgentManager1", "RegisterAgent", GLib.Variant("(os)", (AGENT, "DisplayYesNo")))
        except GLib.Error:   # 이미 알려 두었다
            pass

    def answer(self, yes):
        waiting, self.waiting, self.refused = self.waiting, None, not yes
        if waiting:
            waiting.return_value(None) if yes else waiting.return_dbus_error("org.bluez.Error.Rejected", "")
        self.show(None, None)

    def asked(self, _bus, _sender, _path, _interface, method, args, back):
        what = args.unpack()
        if method == "RequestConfirmation":
            self.waiting = back
            return self.show(f"{what[1]:06d}", self.answer)
        if method == "DisplayPasskey":
            self.show(f"{what[1]:06d}", None)
        elif method == "DisplayPinCode":
            self.show(what[1], None)
        elif method in ("Cancel", "Release"):
            self.waiting = None
            self.show(None, None)
        elif method == "RequestPinCode":   # 번호판이 없는 옛 기기의 번호는 거의 이것이다
            return back.return_value(GLib.Variant("(s)", ("0000",)))
        else:   # 우리가 부르지 않은 기기의 부탁
            return back.return_dbus_error("org.bluez.Error.Rejected", "")
        back.return_value(None)
