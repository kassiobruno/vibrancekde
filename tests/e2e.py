#!/usr/bin/env python3
"""Teste de ponta a ponta do daemon, sem KDE.

Usa um barramento D-Bus privado, um KWin falso (examples/fake_kwin.rs) e um
kscreen-doctor falso com estado (tests/fake-kscreen-doctor). O daemon real é
executado e recebe eventos de foco por D-Bus exatamente como o script do KWin
os enviaria.

Uso:  cargo build --examples && cargo build && \
      dbus-run-session -- python3 tests/e2e.py
"""
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.path.join(ROOT, "target", "debug", "vibrance-kde")
KWIN = os.path.join(ROOT, "target", "debug", "examples", "fake_kwin")
FAKE = os.path.join(ROOT, "tests", "fake-kscreen-doctor")

TMP = "/tmp/vk-e2e"
HOME = os.path.join(TMP, "home")
FAKE_DIR = os.path.join(TMP, "fake")
BINDIR = os.path.join(TMP, "bin")

SVC = "io.github.vibrance_kde"
PATH = "/io/github/vibrance_kde"
IFACE = "io.github.vibrance_kde.Daemon"

failures = []
USER_GAMUT = 20  # valor de 'intensidade de cor' que o usuário já tinha (fake)


def check(cond, msg):
    print(("  ok   " if cond else "  FAIL ") + msg)
    if not cond:
        failures.append(msg)


def state():
    with open(os.path.join(FAKE_DIR, "state.json")) as f:
        return {o["name"]: o for o in json.load(f)["outputs"]}


def wait_for(cond, timeout=10.0, step=0.1):
    end = time.time() + timeout
    while time.time() < end:
        try:
            if cond():
                return True
        except Exception:
            pass
        time.sleep(step)
    return False


def gdbus(method, *args):
    cmd = ["gdbus", "call", "--session", "--dest", SVC, "--object-path", PATH,
           "--method", f"{IFACE}.{method}", *args]
    return subprocess.run(cmd, capture_output=True, text=True, timeout=15)


def window(cls, output="DP-1", caption=""):
    payload = json.dumps({"pid": 0, "class": cls, "name": cls, "caption": caption,
                          "output": output, "fullscreen": True})
    gdbus("WindowActivated", "'" + payload + "'")


def level_of(o):
    """Nível codificado no nome do perfil: vibrance-kde-<monitor>-<nível>-n<sufixo>.icc"""
    m = re.match(r"^vibrance-kde-(.+)-(\d+)-n[0-9a-f]+\.icc$", os.path.basename(o["iccProfilePath"]))
    return int(m.group(2)) if m else None


def effective(o):
    """Saturação realmente ativa no KWin pelo perfil ICC: fonte ICC E perfil carregado,
    e só quando o KWin de fato usa o perfil SDR (sem HDR e sem gama ampla)."""
    if o["hdr"] or o["wcg"]:
        return False
    return o["source"] == "ICC" and o["loaded"] and o["iccProfilePath"] != ""


def gamut_active(o):
    """Intensidade de cor acima do valor do usuário, com o HDR ligado."""
    return o["hdr"] and o["sdrGamut"] > USER_GAMUT


def set_display(output="DP-1", **kw):
    """Liga/desliga HDR e gama ampla no estado do fake (como o usuário faria no Plasma)."""
    path = os.path.join(FAKE_DIR, "state.json")
    st = json.load(open(path))
    for out in st["outputs"]:
        if out["name"] == output:
            out.update(kw)
    json.dump(st, open(path, "w"))


def is_ours(o):
    """Perfil do vibrance-kde ATIVO. O KWin mantém o caminho antigo depois de voltar
    para sRGB, então só conta se a fonte de cor ainda for ICC."""
    return os.path.basename(o["iccProfilePath"]).startswith("vibrance-kde-") and o["source"] == "ICC"


def data_dir():
    """Onde o crate `dirs` guarda dados: macOS usa Library/Application Support, Linux usa XDG."""
    if sys.platform == "darwin":
        return os.path.join(HOME, "Library", "Application Support")
    return os.path.join(HOME, ".local", "share")


def config_dir():
    if sys.platform == "darwin":
        return os.path.join(HOME, "Library", "Application Support")
    return os.path.join(HOME, ".config")


def config_path():
    return os.path.join(config_dir(), "vibrance-kde", "config.toml")


def write_config(text):
    os.makedirs(os.path.dirname(config_path()), exist_ok=True)
    with open(config_path(), "w") as f:
        f.write(text)


CONFIG = """
scale = 2
enabled = true
windows_level = 0
affect_primary_only = false
never_switch_resolution = false

[[apps]]
name = "Counter-Strike 2"
process = "cs2"
level = 40

[[apps]]
name = "Jogo saturado"
process = "vivid"
level = 100

[[apps]]
name = "Jogo em janela"
process = "Windowed.exe"
level = 60
change_resolution = true
resolution = { width = 1920, height = 1080, refresh = 144 }
"""


def main():
    shutil.rmtree(TMP, ignore_errors=True)
    os.makedirs(BINDIR)
    os.makedirs(FAKE_DIR)
    shutil.copy(FAKE, os.path.join(BINDIR, "kscreen-doctor"))
    os.chmod(os.path.join(BINDIR, "kscreen-doctor"), 0o755)
    write_config(CONFIG)

    env = dict(os.environ, HOME=HOME, FAKE_KSCREEN_DIR=FAKE_DIR,
               PATH=BINDIR + os.pathsep + os.environ["PATH"], RUST_LOG="debug",
               VIBRANCE_KDE_DISPLAY_POLL_SECS="1")
    for var in ("XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "APPIMAGE"):
        env.pop(var, None)

    kwin = subprocess.Popen([KWIN], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    time.sleep(0.7)
    log = open(os.path.join(TMP, "daemon.log"), "w")
    daemon = subprocess.Popen([BIN, "--minimized"], env=env, stdout=log, stderr=subprocess.STDOUT)
    try:
        print("== inicialização")
        check(wait_for(lambda: gdbus("Status").returncode == 0, 10), "serviço D-Bus do daemon responde")
        check(wait_for(lambda: daemon.poll() is None, 1), "daemon continua vivo mesmo sem bandeja (sem StatusNotifierWatcher)")
        st = json.loads(gdbus("Status").stdout.strip().strip("()',\n").replace("\\'", "'") or "{}") if False else None

        def kwin_connected():
            out = gdbus("Status").stdout
            return '"kwin_connected":true' in out.replace(" ", "")
        check(wait_for(kwin_connected, 10), "script de foco carregado no KWin (status.kwin_connected)")
        check(os.path.exists(os.path.join(data_dir(), "vibrance-kde", "kwin-focus.js")),
              "script kwin-focus.js instalado no diretório de dados")

        print("== jogo cadastrado ganha foco")
        window("cs2")
        check(wait_for(lambda: is_ours(state()["DP-1"]), 10), "DP-1 recebe perfil ICC do vibrance-kde")
        o = state()["DP-1"]
        check(o["source"] == "ICC", "colorProfileSource = ICC")
        check(o["power"] == "prefer accuracy", "colorPowerTradeoff = preferAccuracy (necessário p/ shader ICC do KWin)")
        check(level_of(o) == 40, "perfil do nível 40%")
        check(effective(o), "perfil carregado no KWin e fonte ICC (saturação efetiva)")
        check(not is_ours(state()["HDMI-A-1"]), "HDMI-A-1 não é alterado (jogo está em DP-1)")
        with open(o["iccProfilePath"], "rb") as f:
            head = f.read(200)
        check(head[36:40] == b"acsp" and head[12:16] == b"mntr", "perfil gravado é um ICC válido (acsp/mntr)")

        print("== outra janela ganha foco (volta ao nível do desktop)")
        window("firefox")
        check(wait_for(lambda: not is_ours(state()["DP-1"]), 10), "perfil removido de DP-1")
        o = state()["DP-1"]
        check(o["source"] == "sRGB" and o["power"].startswith("prefer efficiency"),
              "estado original restaurado (sRGB + eficiência)")
        leftover = [f for f in os.listdir(os.path.join(data_dir(), "color", "icc"))
                    if f.startswith("vibrance-kde-")]
        check(leftover == [], "perfis temporários apagados")

        print("== jogo no segundo monitor")
        window("CS2", output="HDMI-A-1")  # maiúsculas: comparação sem diferenciar caixa
        check(wait_for(lambda: is_ours(state()["HDMI-A-1"]), 10), "HDMI-A-1 recebe o perfil")
        check(not is_ours(state()["DP-1"]), "DP-1 permanece normal")
        window("firefox")
        check(wait_for(lambda: not is_ours(state()["HDMI-A-1"]), 10), "HDMI-A-1 restaurado")

        print("== troca de resolução (jogo em janela)")
        window("windowed", output="DP-1")  # casa com 'Windowed.exe' (ignora .exe e caixa)
        check(wait_for(lambda: state()["DP-1"]["currentModeId"] == "2", 10), "resolução trocada para 1920x1080@144")
        check(level_of(state()["DP-1"]) == 60, "nível 60% aplicado junto")
        window("firefox")
        check(wait_for(lambda: state()["DP-1"]["currentModeId"] == "1", 10), "resolução original restaurada")
        check(wait_for(lambda: not is_ours(state()["DP-1"]), 10), "cor restaurada")

        print("== opção 'nunca trocar a resolução'")
        write_config(CONFIG.replace("never_switch_resolution = false", "never_switch_resolution = true"))
        gdbus("Reload")
        time.sleep(0.5)
        window("windowed")
        check(wait_for(lambda: is_ours(state()["DP-1"]), 10), "vibrance ainda é aplicado")
        check(state()["DP-1"]["currentModeId"] == "1", "resolução NÃO foi trocada")
        window("firefox")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)

        print("== somente monitor principal")
        write_config(CONFIG.replace("affect_primary_only = false", "affect_primary_only = true"))
        gdbus("Reload")
        time.sleep(0.5)
        window("cs2", output="HDMI-A-1")
        time.sleep(1.5)
        check(not is_ours(state()["HDMI-A-1"]) and not is_ours(state()["DP-1"]),
              "jogo no monitor secundário não altera nada")
        window("cs2", output="DP-1")
        check(wait_for(lambda: is_ours(state()["DP-1"]), 10), "jogo no principal aplica vibrance")
        window("firefox")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)

        print("== nível do desktop")
        write_config(CONFIG.replace("windows_level = 0", "windows_level = 20"))
        gdbus("Reload")
        check(wait_for(lambda: is_ours(state()["DP-1"]) and is_ours(state()["HDMI-A-1"]), 10),
              "nível 60% aplicado em todos os monitores")
        check(level_of(state()["DP-1"]) == 20, "perfil do nível 20%")
        window("cs2")
        check(wait_for(lambda: level_of(state()["DP-1"]) == 40, 10), "jogo sobe para 40% em DP-1")
        check(level_of(state()["HDMI-A-1"]) == 20, "HDMI-A-1 fica em 20%")

        print("== desativar o observador")
        gdbus("SetEnabled", "false")
        check(wait_for(lambda: not is_ours(state()["DP-1"]) and not is_ours(state()["HDMI-A-1"]), 10),
              "tudo volta ao normal")
        gdbus("SetEnabled", "true")
        check(wait_for(lambda: is_ours(state()["DP-1"]), 10), "reativar volta a aplicar")

        print("== pré-visualização ao vivo")
        window("firefox")
        write_config(CONFIG)  # desktop 50
        gdbus("Reload")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)
        gdbus("Preview", "70")
        check(wait_for(lambda: level_of(state()["DP-1"]) == 70, 10), "preview aplica 70%")
        gdbus("Preview", "int32 -1")
        check(wait_for(lambda: not is_ours(state()["DP-1"]), 10), "fim do preview restaura")

        print("== configuração da escala antiga (50% a 200%) é convertida sozinha")
        window("firefox")
        old_cfg = """
windows_level = 50
[[apps]]
name = "Counter-Strike 2"
process = "cs2"
level = 80
"""                                                     # sem 'scale': escala antiga (80 = 1,6x)
        write_config(old_cfg)
        gdbus("Reload")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)
        window("cs2")
        check(wait_for(lambda: level_of(state()["DP-1"]) == 20, 10),
              "nível antigo 80 (1,6x) vira 20 na escala nova (1 + 3*0,2 = 1,6x)")
        window("firefox")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)
        write_config(CONFIG)
        gdbus("Reload")
        time.sleep(0.5)

        print("== BUG: reiniciou a sessão e o jogo abre com a cor padrão")
        window("firefox")
        write_config(CONFIG)
        gdbus("Reload")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)
        window("cs2")
        check(wait_for(lambda: effective(state()["DP-1"]), 10), "1ª vez: vibrance efetivo")
        first_path = state()["DP-1"]["iccProfilePath"]
        window("firefox")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)
        window("cs2")
        check(wait_for(lambda: effective(state()["DP-1"]), 10), "2ª vez na mesma sessão: vibrance efetivo")
        check(state()["DP-1"]["iccProfilePath"] != first_path,
              "o caminho do perfil muda a cada aplicação (senão o KWin não recarrega)")
        window("firefox")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)
        daemon.send_signal(signal.SIGTERM)
        daemon.wait(timeout=20)
        # reinício do PC: o KWin tenta recarregar o caminho salvo, mas o arquivo foi apagado
        # na limpeza, então fica sem perfil carregado (IccProfile::load(...).value_or(nullptr))
        st = json.load(open(os.path.join(FAKE_DIR, "state.json")))
        for out in st["outputs"]:
            out["loaded"] = False
        json.dump(st, open(os.path.join(FAKE_DIR, "state.json"), "w"))
        check(state()["DP-1"]["iccProfilePath"] != "", "pré-condição: o KWin guardou o caminho do perfil antigo")
        daemon = subprocess.Popen([BIN, "--minimized"], env=env, stdout=log, stderr=subprocess.STDOUT)
        check(wait_for(lambda: gdbus("Status").returncode == 0, 10), "daemon reiniciado")
        wait_for(lambda: '"kwin_connected":true' in gdbus("Status").stdout.replace(" ", ""), 10)
        window("cs2")
        check(wait_for(lambda: effective(state()["DP-1"]), 10),
              "após reiniciar, o jogo abre com o vibrance já ativo (sem precisar mexer na barra)")
        window("firefox")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)

        print("== HDR ligado: vibrance pela intensidade de cor (sdrGamut)")
        window("firefox")
        write_config(CONFIG)
        gdbus("Reload")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)
        set_display(hdr=True, wcg=True)               # o usuário liga o HDR no Plasma
        window("cs2")                                  # jogo com 80%
        check(wait_for(lambda: gamut_active(state()["DP-1"]), 10), "HDR: intensidade de cor aplicada")
        check(state()["DP-1"]["sdrGamut"] == 52, "40% da barra = 20 + (100-20)*0,4 = 52% de intensidade de cor")
        check(not is_ours(state()["DP-1"]), "HDR: nenhum perfil ICC é aplicado (o KWin o ignoraria)")
        check(state()["DP-1"]["source"] == "sRGB", "HDR: o perfil ICC do SDR não é tocado")
        window("firefox")
        check(wait_for(lambda: state()["DP-1"]["sdrGamut"] == USER_GAMUT, 10),
              "HDR: o valor original da intensidade de cor volta ao sair do jogo")

        print("== HDR ligado com o jogo já aberto (atalho de HDR do Plasma)")
        set_display(hdr=False, wcg=False)
        window("cs2")
        check(wait_for(lambda: effective(state()["DP-1"]), 10), "SDR: perfil ICC efetivo")
        set_display(hdr=True, wcg=True)               # liga o HDR SEM trocar o foco
        check(wait_for(lambda: gamut_active(state()["DP-1"]), 15),
              "o app percebe o HDR e passa para a intensidade de cor sozinho")
        check(wait_for(lambda: state()["DP-1"]["source"] == "sRGB", 5), "e desfaz o perfil ICC que ficou para trás")
        set_display(hdr=False, wcg=False)             # desliga o HDR, jogo ainda aberto
        check(wait_for(lambda: effective(state()["DP-1"]), 15), "ao desligar o HDR volta ao perfil ICC")
        check(state()["DP-1"]["sdrGamut"] == USER_GAMUT, "e devolve a intensidade de cor original")
        window("firefox")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)

        print("== gama ampla sem HDR: o KWin ignora o ICC, então o app não mexe no monitor")
        set_display(hdr=False, wcg=True)
        before = open(os.path.join(FAKE_DIR, "calls.log")).read().count("\n")
        window("cs2")
        time.sleep(2)
        after_calls = open(os.path.join(FAKE_DIR, "calls.log")).read().splitlines()[before:]
        mutating = [c for c in after_calls if c.startswith("output.")]
        check(mutating == [], "nenhuma alteração enviada ao monitor com WCG sem HDR")
        out = gdbus("Status").stdout.replace("\\", "")
        check("Gama ampla" in out and "unsupported" in out, "o status informa por que não há vibrance")
        set_display(hdr=False, wcg=False)
        window("firefox")
        time.sleep(1)

        print("== queda do app com a intensidade de cor aplicada (HDR)")
        set_display(hdr=True, wcg=True)
        # kscreen-doctor lento: o monitor muda, mas o comando demora a retornar. O app morre
        # nessa janela, ANTES de terminar a aplicação (pior caso para guardar o original).
        open(os.path.join(FAKE_DIR, "delay"), "w").write("1.5")
        window("cs2")
        check(wait_for(lambda: gamut_active(state()["DP-1"]), 10), "o monitor foi alterado (comando ainda em curso)")
        daemon.kill(); daemon.wait()                   # morreu sem restaurar
        os.remove(os.path.join(FAKE_DIR, "delay"))
        check(gamut_active(state()["DP-1"]), "pré-condição: intensidade de cor ficou alterada")
        daemon = subprocess.Popen([BIN, "--minimized"], env=env, stdout=log, stderr=subprocess.STDOUT)
        check(wait_for(lambda: state()["DP-1"]["sdrGamut"] == USER_GAMUT, 15),
              "o novo daemon restaura a intensidade de cor original ao iniciar")
        set_display(hdr=False, wcg=False)

        print("== encerramento com HDR ligado restaura a intensidade de cor")
        set_display(hdr=True, wcg=True)
        wait_for(lambda: gdbus("Status").returncode == 0, 10)
        window("cs2")
        wait_for(lambda: gamut_active(state()["DP-1"]), 10)
        daemon.send_signal(signal.SIGTERM)
        daemon.wait(timeout=20)
        check(state()["DP-1"]["sdrGamut"] == USER_GAMUT, "SIGTERM devolve a intensidade de cor original")
        set_display(hdr=False, wcg=False)
        daemon = subprocess.Popen([BIN, "--minimized"], env=env, stdout=log, stderr=subprocess.STDOUT)
        wait_for(lambda: gdbus("Status").returncode == 0, 10)
        wait_for(lambda: '"kwin_connected":true' in gdbus("Status").stdout.replace(" ", ""), 10)

        print("== nível máximo (100% = saturação 4x) e limites")
        window("firefox")
        write_config(CONFIG)
        gdbus("Reload")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)
        window("vivid")                                # perfil com 100% (máximo)
        check(wait_for(lambda: effective(state()["DP-1"]), 10), "SDR: nível máximo (100%) aplicado e efetivo")
        check(level_of(state()["DP-1"]) == 100, "perfil do nível 100% (saturação máxima, 4x)")
        with open(state()["DP-1"]["iccProfilePath"], "rb") as f:
            prof = f.read()
        check(prof[36:40] == b"acsp" and int.from_bytes(prof[0:4], "big") == len(prof),
              "perfil de 4x é um ICC válido (assinatura e tamanho do cabeçalho conferem)")
        window("firefox")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)
        gdbus("Preview", "75")
        check(wait_for(lambda: level_of(state()["DP-1"]) == 75, 10), "pré-visualização aceita 75%")
        gdbus("Preview", "int32 250")                  # acima do máximo: limitado a 100
        check(wait_for(lambda: level_of(state()["DP-1"]) == 100, 10), "acima de 100% é limitado a 100%")
        gdbus("Preview", "int32 -1")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)
        write_config(CONFIG.replace("windows_level = 0", "windows_level = 80"))
        gdbus("Reload")
        check(wait_for(lambda: level_of(state()["DP-1"]) == 80, 10), "nível do desktop em 80%")
        write_config(CONFIG)
        gdbus("Reload")
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)
        r = subprocess.run([BIN, "set", "DP-1", "100"], env=env, capture_output=True, text=True)
        check(r.returncode == 0 and level_of(state()["DP-1"]) == 100, "CLI: set DP-1 100")
        r = subprocess.run([BIN, "set", "DP-1", "101"], env=env, capture_output=True, text=True)
        check(r.returncode != 0, "CLI: 101 é rejeitado")
        subprocess.run([BIN, "reset"], env=env, capture_output=True)
        wait_for(lambda: not is_ours(state()["DP-1"]), 10)

        print("== HDR: a barra inteira trabalha, de 0% (valor do usuário) a 100% (máximo do KDE)")
        set_display(hdr=True, wcg=True)
        window("vivid")                                # 100% no HDR
        check(wait_for(lambda: state()["DP-1"]["sdrGamut"] == 100, 10),
              "HDR: 100% da barra = 100% de intensidade de cor (máximo do KDE)")
        window("firefox")
        wait_for(lambda: state()["DP-1"]["sdrGamut"] == USER_GAMUT, 10)
        for bar, want in ((25, 40), (50, 60), (75, 80)):   # 20 + 80 * bar/100
            gdbus("Preview", str(bar))
            check(wait_for(lambda: state()["DP-1"]["sdrGamut"] == want, 10),
                  f"HDR: {bar}% da barra = {want}% de intensidade de cor (cresce ao longo da barra)")
        gdbus("Preview", "int32 -1")
        check(wait_for(lambda: state()["DP-1"]["sdrGamut"] == USER_GAMUT, 10), "HDR: fim do preview devolve o valor do usuário")
        window("vivid")
        wait_for(lambda: state()["DP-1"]["sdrGamut"] == 100, 10)
        check(not is_ours(state()["DP-1"]), "HDR: nenhum perfil ICC é aplicado")
        window("firefox")
        check(wait_for(lambda: state()["DP-1"]["sdrGamut"] == USER_GAMUT, 10), "HDR: valor original volta")
        set_display(hdr=False, wcg=False)
        time.sleep(1.5)

        print("== encerramento limpo restaura os monitores")
        window("cs2")
        wait_for(lambda: is_ours(state()["DP-1"]), 10)
        daemon.send_signal(signal.SIGTERM)
        try:
            daemon.wait(timeout=20)
        except subprocess.TimeoutExpired:
            daemon.kill()
        check(daemon.returncode == 0, f"daemon encerrou com código 0 (foi {daemon.returncode})")
        check(not is_ours(state()["DP-1"]), "SIGTERM restaura DP-1")
        check(state()["DP-1"]["source"] == "sRGB", "fonte de cor original")

        print("== recuperação de sessão interrompida (perfil nosso já aplicado)")
        subprocess.run([BIN, "set", "DP-1", "40"], env=env, check=True, capture_output=True)
        check(is_ours(state()["DP-1"]), "pré-condição: DP-1 ficou com perfil (simula crash)")
        daemon = subprocess.Popen([BIN, "--minimized"], env=env, stdout=log, stderr=subprocess.STDOUT)
        check(wait_for(lambda: not is_ours(state()["DP-1"]), 15), "novo daemon limpa o perfil antigo ao iniciar")
        daemon.send_signal(signal.SIGTERM)
        daemon.wait(timeout=20)

        print("== CLI")
        r = subprocess.run([BIN, "set", "HDMI-A-1", "50"], env=env, capture_output=True, text=True)
        check(r.returncode == 0 and is_ours(state()["HDMI-A-1"]), "set aplica nível manual")
        r = subprocess.run([BIN, "reset"], env=env, capture_output=True, text=True)
        check(r.returncode == 0 and not is_ours(state()["HDMI-A-1"]), "reset remove o vibrance")
        r = subprocess.run([BIN, "set", "DP-1", "101"], env=env, capture_output=True, text=True)
        check(r.returncode != 0, "nível fora da faixa é rejeitado")
        r = subprocess.run([BIN, "set", "XX-9", "40"], env=env, capture_output=True, text=True)
        check(r.returncode != 0, "monitor inexistente é rejeitado")
    finally:
        for p in (daemon, kwin):
            if p.poll() is None:
                p.kill()
        log.close()

    print()
    if failures:
        print(f"{len(failures)} verificação(ões) falharam:")
        for f in failures:
            print("  -", f)
        print("\n--- fim do log do daemon ---")
        print("".join(open(os.path.join(TMP, "daemon.log")).readlines()[-40:]))
        sys.exit(1)
    print("todas as verificações passaram")


if __name__ == "__main__":
    main()
