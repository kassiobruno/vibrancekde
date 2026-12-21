# Changelog

## Não lançado

- **Nova escala da barra: 0% é o padrão do monitor e 100% é o máximo.** Antes 50% era o "normal"
  (herança do vibranceGUI) e a metade de baixo da barra não existia. A escala é linear:
  no SDR vai de 1x a 4x de saturação; no HDR vai do valor de intensidade de cor que você já tinha
  até 100%, trabalhando ao longo de toda a barra.
- Configurações antigas são convertidas sozinhas, mantendo a mesma saturação (por exemplo, o antigo
  100% = 2x vira 33%). O arquivo passa a ter o campo `scale = 2`.
- `vibrance-kde set <monitor> <0 a 100>`.
- O gerador de perfil foi validado até 4x simulando o pipeline do KWin (erro máximo de 0,08/255), e
  os perfis até 2x continuam idênticos, byte a byte, aos gerados pelo liblcms2.

## 0.1.4

- **Correção:** se o programa fosse encerrado de forma brusca (queda, `kill`) exatamente entre
  alterar a "intensidade de cor" do monitor e gravar o valor original em disco, o próximo início
  não sabia qual era o valor do usuário e tratava o nosso como se fosse dele. O original agora
  é gravado em disco antes de alterar o monitor.

## 0.1.3

- **HDR:** com o HDR do KDE ligado a saturação não funcionava, porque o KWin ignora o perfil ICC do
  modo SDR e usa um par de propriedades separado para HDR. Agora, com o HDR ligado, o vibrance usa a
  "intensidade de cor" nativa do KDE (`sdrGamut`), e o valor original do usuário é guardado e
  restaurado ao sair do jogo, ao encerrar o app e depois de uma queda.
- Ligar ou desligar o HDR com o jogo aberto é percebido sozinho e troca de método.
- Gama ampla (WCG) sem HDR: o KWin descarta perfis ICC, então o programa não altera o monitor e a
  janela e o `list-outputs` explicam o motivo.

## 0.1.2

- **Correção:** depois de abrir o programa pela primeira vez na sessão ou de reiniciar o PC, o
  jogo abria com a cor padrão (a barra de vibrance só "pegava" depois de ser movida). O KWin
  guarda o caminho do último perfil ICC, mas perde o perfil em memória no reinício (o arquivo já
  tinha sido apagado). Como o `kscreen-doctor` só reenvia o perfil quando o caminho muda, o
  mesmo nível gerava o mesmo caminho e o KWin nunca o carregava. Agora cada aplicação gera um
  arquivo com nome inédito (`vibrance-kde-<monitor>-<nível>-n<sufixo>.icc`).

## 0.1.1

- Interface: os blocos "Vibrance", "Programas" e "Monitores" passam a ocupar a largura
  inteira da janela (antes tinham larguras diferentes e ficavam desalinhados).
- README com capturas de tela e os ícones da bandeja.
- Release: `SHA256SUMS` não lista mais a si mesmo e o pacote `-debug` não é mais anexado.
- Novo modo de desenvolvimento para gerar as capturas (`--features screenshots`), fora dos
  binários e pacotes publicados.

## 0.1.0

- Primeira versão: daemon com bandeja, script de foco no KWin, perfil ICC em Rust puro,
  janela de configurações, autostart minimizado, troca de resolução por jogo, AppImage e
  PKGBUILD para o AUR.
