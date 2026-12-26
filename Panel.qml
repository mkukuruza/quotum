import QtQuick
import QtQuick.Controls
import Quickshell
import Quickshell.Io
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "Model.js" as Model

Panel {
  id: root
  moduleName: "mkukuruza.quotum"
  ipcTarget: "mkukuruza.quotum"
  manageIpc: false

  readonly property string homeQuotumBin: (Quickshell.env("HOME") || "") + "/.local/bin/quotum"
  property string quotumBin: "quotum"
  property bool missingBinary: false
  readonly property string glyph: "\u{F16A3}"

  readonly property color fg: root.bar ? root.bar.foreground : Commons.Color.foreground
  readonly property color urgent: root.bar ? root.bar.urgent : Commons.Color.urgent
  readonly property color dim: Util.luminance(root.surface) >= 0.5 ? Qt.rgba(root.fg.r, root.fg.g, root.fg.b, 0.58) : Qt.darker(root.fg, 1.5)
  readonly property color surface: Commons.Color.popups.background
  readonly property color track: Style.selectedFillFor(root.fg, Commons.Color.accent)
  readonly property string fontFamily: root.bar ? root.bar.fontFamily : Style.font.family

  Commons.Translations { id: strings; directory: Qt.resolvedUrl("i18n") }

  readonly property int refreshSec: Model.clamp(setting("refreshIntervalSec", 300), 30, 3600)
  readonly property bool showLabel: setting("showLabel", false) === true

  // ---- The newest report ----
  property var entries: []
  property bool loaded: false
  property bool failed: false
  property double fetchedAtMs: 0
  property double nowMs: Date.now()
  property bool pendingRefresh: false
  property bool pendingForce: false

  readonly property real topPercent: Model.bindingPercent(entries)
  readonly property bool alarming: Model.isAlarming(entries)

  readonly property var providerCounts: {
    var counts = {}
    for (var i = 0; i < entries.length; i++) {
      var id = entries[i].providerId
      counts[id] = (counts[id] || 0) + 1
    }
    return counts
  }

  function countOf(providerId) {
    return providerCounts[providerId] || 0
  }

  TextMetrics {
    id: widestValue
    font.family: root.fontFamily
    font.pixelSize: Style.font.bodySmall
    text: "100% · 6d 23h"
  }

  readonly property string tooltip: {
    if (!loaded || entries.length === 0) return strings.t("tooltipEmpty")
    var parts = [strings.tn("accounts", entries.length).arg(Commons.I18n.formatNumber(entries.length))]
    if (topPercent >= 0)
      parts.push(strings.t("tooltipPeak").arg(Commons.I18n.formatNumber(Math.round(topPercent * 100))))
    return strings.t("tooltip").arg(Model.sanitizeText(parts.join(" · "), 120))
  }

  readonly property string heroMeta: {
    if (missingBinary) return strings.t("missingBin")
    if (failed) return strings.t("reportFailed")
    if (!loaded) return strings.t("refreshing")
    if (usageProc.running) return strings.t("refreshing")
    return strings.tn("accounts", entries.length).arg(Commons.I18n.formatNumber(entries.length))
  }

  function handleReport(text) {
    var report = Model.parseReport(text)
    if (!report.ok) {
      failed = true
      return
    }
    failed = false
    loaded = true
    entries = report.entries
    fetchedAtMs = Date.now()
    nowMs = Date.now()
  }

  function refreshNow(force) {
    if (usageProc.running) {
      pendingRefresh = true
      pendingForce = pendingForce || force === true
      return
    }
    usageProc.command = force === true ? [quotumBin, "usage", "--force"] : [quotumBin, "usage"]
    usageProc.running = true
  }

  function saveSetting(key, value) {
    var next = Object.assign({}, root.settings)
    next[key] = value
    root.settings = next
    if (root.bar && root.bar.shell) root.bar.shell.updateEntryInline(root.moduleName, root.settings)
  }

  function switchTo(entry) {
    if (switchProc.running) return
    switchProc.command = [quotumBin, "switch", entry.providerId, entry.accountId]
    switchProc.running = true
  }

  function launch(entry) {
    var title = strings.t("launchTitle").arg(Model.sanitizeText(root.displayName(entry), 48))
    Util.execArgv(["omarchy-launch-tui", "--app-id=org.omarchy.agent", "--title=" + title,
                   quotumBin, "launch", entry.providerId, entry.accountId])
    root.close()
  }

  // ---- Keyboard cursor over the buttons: one row per account with any ----
  readonly property var actionRows: {
    var rows = []
    for (var i = 0; i < entries.length; i++) {
      var acts = []
      if (entries[i].canSwitch) acts.push("switch")
      if (entries[i].canLaunch) acts.push("launch")
      if (acts.length > 0) rows.push({ index: i, actions: acts })
    }
    return rows
  }
  readonly property var rowCounts: actionRows.map(function(r) { return r.actions.length })
  property int cursorRow: 0
  property int cursorCol: 0
  property bool cursorActive: false

  function cursorOn(entryIndex, action) {
    if (!cursorActive || cursorRow >= actionRows.length) return false
    var row = actionRows[cursorRow]
    return row.index === entryIndex && row.actions[Math.min(cursorCol, row.actions.length - 1)] === action
  }

  function pointAt(entryIndex, action) {
    for (var r = 0; r < actionRows.length; r++) {
      if (actionRows[r].index !== entryIndex) continue
      cursorRow = r
      cursorCol = Math.max(0, actionRows[r].actions.indexOf(action))
      cursorActive = true
      return
    }
  }

  function move(dx, dy) {
    if (actionRows.length === 0) return
    if (!cursorActive) { cursorActive = true; return }
    var next = Model.moveCursor(rowCounts, cursorRow, cursorCol, dx, dy)
    cursorRow = next.row
    cursorCol = next.col
  }

  function activate() {
    if (!cursorActive || cursorRow >= actionRows.length) return
    var row = actionRows[cursorRow]
    var action = row.actions[Math.min(cursorCol, row.actions.length - 1)]
    if (action === "switch") switchTo(entries[row.index])
    else launch(entries[row.index])
  }

  // ---- Time left, in the user's language ----
  readonly property var durations: ({
    days: function(d, h) { return strings.t("durDaysHours").arg(Commons.I18n.formatNumber(d)).arg(Commons.I18n.formatNumber(h)) },
    hours: function(h, m) { return strings.t("durHoursMinutes").arg(Commons.I18n.formatNumber(h)).arg(Commons.I18n.formatNumber(m)) },
    minutes: function(m) { return strings.t("durMinutes").arg(Commons.I18n.formatNumber(m)) }
  })

  function countdown(iso) {
    return Model.formatCountdown(iso, nowMs, durations)
  }

  function paceText(pace) {
    if (!pace) return ""
    var ratio = Commons.I18n.formatNumber(pace.ratio, 1)
    if (!pace.early) return strings.t("paceWithin").arg(ratio)
    return strings.t("paceRunsOut").arg(ratio).arg(Model.formatDurationMs(pace.runsOutMs, durations))
  }

  function displayName(entry) {
    var account = (countOf(entry.providerId) > 1 || entry.accountId !== "main") ? entry.accountLabel : ""
    return account !== "" ? entry.providerName + " (" + account + ")" : entry.providerName
  }

  function limitTitle(label) {
    var key = Model.labelKey(label)
    return key !== "" ? strings.t(key) : label
  }

  function statusPill(entry) {
    if (entry.status === "paused") return strings.t("statusPaused")
    if (entry.status === "stale") return strings.t("statusStale")
    if (entry.status === "auth_required") return strings.t("statusAuth")
    if (entry.status === "unavailable") return entry.statusText
    return ""
  }

  function updatedText() {
    if (fetchedAtMs <= 0) return ""
    var ago = nowMs - fetchedAtMs
    if (ago < 60000) return strings.t("updatedNow")
    return strings.t("updatedAgo").arg(durations.minutes(Math.floor(ago / 60000)))
  }

  ShellIpc {
    target: "mkukuruza.quotum"

    function open() { root.open() }
    function close() { root.close() }
    function show() { root.open() }
    function hide() { root.close() }
    function toggle() { root.toggle() }
    function refresh() { root.refreshNow(true) }
  }

  onOpenedChanged: {
    if (opened) {
      cursorRow = 0
      cursorCol = 0
      cursorActive = false
      nowMs = Date.now()
      if (Date.now() - fetchedAtMs > 60000) refreshNow(false)
    }
  }

  Process {
    id: binProbe
    command: ["/usr/bin/test", "-x", root.homeQuotumBin]
    onExited: function(code) {
      root.quotumBin = code === 0 ? root.homeQuotumBin : "quotum"
      root.refreshNow(false)
    }
  }

  Process {
    id: usageProc
    stdout: StdioCollector {
      waitForEnd: true
      onStreamFinished: root.handleReport(text)
    }
    onExited: function(code) {
      if (code === 127) {
        root.missingBinary = true
        root.failed = true
      } else if (code === 0) {
        root.missingBinary = false
      } else if (!root.loaded) {
        root.failed = true
      }
      if (root.pendingRefresh) {
        var force = root.pendingForce
        root.pendingRefresh = false
        root.pendingForce = false
        root.refreshNow(force)
      }
    }
  }

  Process {
    id: switchProc
    onExited: root.refreshNow(false)
  }

  // The first look waits a moment so the shell's own start stays crisp.
  Timer {
    interval: 400
    running: true
    repeat: false
    onTriggered: binProbe.running = true
  }
  Timer {
    id: pollTimer
    interval: root.refreshSec * 1000
    running: true
    repeat: true
    onTriggered: root.refreshNow(false)
  }
  // Countdowns tick only while the panel is on screen.
  Timer {
    interval: 30000
    running: root.opened
    repeat: true
    onTriggered: root.nowMs = Date.now()
  }

  implicitWidth: button.implicitWidth
  implicitHeight: button.implicitHeight

  BarIconButton {
    id: button
    anchors.fill: parent
    bar: root.bar
    text: root.glyph
    active: root.alarming
    labelText: root.showLabel && !vertical && root.topPercent >= 0
      ? Commons.I18n.formatNumber(Math.round(root.topPercent * 100)) + "%" : ""
    tooltipText: root.tooltip
    onPressed: function(buttonCode) {
      if (buttonCode === Qt.RightButton) root.saveSetting("showLabel", !root.showLabel)
      else if (buttonCode === Qt.MiddleButton) root.refreshNow(true)
      else root.toggle()
    }
  }

  KeyboardPanel {
    id: panel
    anchorItem: button
    owner: root
    bar: root.bar
    open: root.opened
    focusTarget: panel.loadedContent
    contentWidth: panel.fittedContentWidth(Style.space(400))
    contentHeight: panel.fittedContentHeight(panel.loadedContentHeight, Style.space(860))

    content: PanelKeyCatcher {
      anchors.fill: parent
      implicitHeight: column.implicitHeight
      onMoveRequested: function(dx, dy) { root.move(dx, dy) }
      onActivateRequested: root.activate()
      onCloseRequested: root.close()
      onTabRequested: function(direction) { root.switchPanel(direction) }
      onTextKey: function(t) { if (t === "r" || t === "R") root.refreshNow(true) }

      Flickable {
        id: flick
        readonly property real overhang: Style.space(8)
        readonly property real reach: panel.padding - Style.space(4)
        anchors.fill: parent
        anchors.leftMargin: -overhang
        anchors.rightMargin: -reach
        contentWidth: width
        contentHeight: column.implicitHeight
        clip: true
        boundsBehavior: Flickable.StopAtBounds
        flickableDirection: Flickable.VerticalFlick
        interactive: contentHeight > height
        ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }

        Column {
          id: column
          x: LayoutMirroring.enabled ? flick.reach : flick.overhang
          width: flick.width - flick.overhang - flick.reach
          spacing: Style.space(16)

          PanelHero {
            width: parent.width
            title: strings.t("title")
            meta: root.heroMeta
            foreground: root.fg
            fontFamily: root.fontFamily
            iconComponent: Component {
              PlainText {
                text: root.glyph
                color: root.fg
                font.family: root.fontFamily
                font.pixelSize: Style.font.display
              }
            }
            trailingControl: Component {
              HeroButton {
                hasCursor: false
                fontFamily: root.fontFamily
                glyph: "\u{F0450}"
                tooltip: strings.t("refresh")
                onClicked: root.refreshNow(true)
              }
            }
          }

          PlainText {
            visible: root.missingBinary || (root.loaded && root.entries.length === 0)
            width: parent.width
            text: root.missingBinary ? strings.t("missingBin") : strings.t("empty")
            color: root.dim
            font.family: root.fontFamily
            font.pixelSize: Style.font.bodySmall
            wrapMode: Text.WordWrap
          }

          Repeater {
            model: root.entries

            EntrySection {
              required property var modelData
              required property int index
              width: column.width
              entry: modelData
              entryIndex: index
            }
          }

          PlainText {
            visible: root.loaded
            width: parent.width
            topPadding: Style.space(2)
            text: [root.updatedText(), strings.t("footer")].filter(function(p) { return p !== "" }).join(" · ")
            color: root.dim
            font.family: root.fontFamily
            font.pixelSize: Style.font.caption
            horizontalAlignment: Text.AlignHCenter
            elide: Text.ElideRight
          }
        }
      }
    }
  }

  // The brand mark, light or dark to suit the surface, a plain one if a
  // mark is missing.
  component ProviderMark: Item {
    id: mark
    property string iconId: "custom"
    property real size: Style.font.heading
    readonly property bool lightSurface: Util.luminance(root.surface) >= 0.5
    readonly property var candidates: [
      Qt.resolvedUrl("assets/" + mark.iconId + (lightSurface ? "-light" : "") + ".svg"),
      Qt.resolvedUrl("assets/" + mark.iconId + ".svg"),
      Qt.resolvedUrl("assets/custom.svg")
    ]
    property int attempt: 0
    onIconIdChanged: attempt = 0
    width: size
    height: size

    Image {
      anchors.fill: parent
      source: mark.attempt < mark.candidates.length ? mark.candidates[mark.attempt] : ""
      sourceSize.width: mark.size * 2
      sourceSize.height: mark.size * 2
      fillMode: Image.PreserveAspectFit
      onStatusChanged: if (status === Image.Error && mark.attempt < mark.candidates.length)
        Qt.callLater(function() { mark.attempt++ })
    }
  }

  component Meter: Item {
    id: meter
    property real value: 0
    property bool alarming: false
    property bool warning: false
    property var markers: []
    property real pace: -1
    property real thickness: Math.max(Style.space(4), Math.round(Style.spacing.controlHeight * 0.14))
    implicitHeight: thickness

    Rectangle {
      id: meterTrack
      anchors.fill: parent
      radius: height / 2
      color: root.track
    }
    Rectangle {
      anchors.left: meterTrack.left
      anchors.verticalCenter: meterTrack.verticalCenter
      height: meterTrack.height
      radius: meterTrack.radius
      width: meterTrack.width * Model.clamp(meter.value, 0, 1)
      color: meter.alarming ? root.urgent : (meter.warning ? Commons.Color.warning : root.fg)
      Behavior on width { NumberAnimation { duration: Style.duration(260); easing.type: Easing.OutCubic } }
      Behavior on color { ColorAnimation { duration: Style.duration(200) } }
    }
    Rectangle {
      visible: meter.pace >= 0
      width: Math.max(2, Math.round(meter.thickness * 0.4))
      radius: width / 2
      height: meter.thickness * 2.2
      anchors.verticalCenter: meterTrack.verticalCenter
      readonly property real along: Model.clamp(meterTrack.width * Model.clamp(meter.pace, 0, 1) - width / 2, 0, meterTrack.width - width)
      x: LayoutMirroring.enabled ? meterTrack.width - width - along : along
      color: Commons.Color.accent
    }
    Repeater {
      model: meter.markers
      Rectangle {
        required property var modelData
        width: Math.max(2, Math.round(meter.thickness * 0.5))
        height: meter.thickness * 2.5
        radius: width / 2
        anchors.verticalCenter: meterTrack.verticalCenter
        readonly property real along: Model.clamp(meterTrack.width * Model.clamp(modelData.percent, 0, 1) - width / 2, 0, meterTrack.width - width)
        x: LayoutMirroring.enabled ? meterTrack.width - width - along : along
        color: meter.alarming ? root.urgent : root.fg
      }
    }
  }

  component LimitRow: Item {
    id: row
    property var limit: null
    property bool stale: false
    readonly property string reset: row.limit ? root.countdown(row.limit.resetsAt) : ""
    readonly property var pace: row.limit ? Model.paceFor(row.limit, root.nowMs) : null
    readonly property string percentText: row.limit ? Commons.I18n.formatNumber(Math.round(row.limit.percent * 100)) + "%" : ""
    implicitHeight: Math.max(title.implicitHeight, value.implicitHeight)
    opacity: row.stale ? 0.6 : 1

    HoverHandler { id: hover }
    PanelToolTip {
      visible: hover.hovered && !!row.limit
      text: {
        if (!row.limit) return ""
        var name = root.limitTitle(row.limit.label)
        var used = Commons.I18n.formatNumber(Math.round(row.limit.percent * 100))
        var lines = [row.reset !== ""
          ? strings.t("usedResets").arg(name).arg(used).arg(row.reset)
          : strings.t("used").arg(name).arg(used)]
        if (row.pace) lines.push(root.paceText(row.pace))
        if (row.limit.usedLabel !== "") lines.push(row.limit.usedLabel)
        for (var i = 0; i < row.limit.ticks.length; i++)
          lines.push(strings.t("tick").arg(Model.sanitizeText(row.limit.ticks[i].label, 32))
            .arg(Commons.I18n.formatNumber(Math.round(row.limit.ticks[i].percent * 100))))
        return lines.join("\n")
      }
    }

    PlainText {
      id: title
      width: parent.width * 0.34
      anchors.verticalCenter: parent.verticalCenter
      text: row.limit ? root.limitTitle(row.limit.label) : ""
      color: root.fg
      font.family: root.fontFamily
      font.pixelSize: Style.font.bodySmall
      elide: Text.ElideRight
    }
    Meter {
      anchors.left: title.right
      anchors.right: value.left
      anchors.rightMargin: Style.space(14)
      anchors.verticalCenter: parent.verticalCenter
      value: row.limit ? row.limit.percent : 0
      alarming: !!row.limit && row.limit.percent >= 0.9
      warning: !!row.limit && (row.limit.percent >= 0.75 || (!!row.pace && row.pace.early && row.limit.percent >= 0.5))
      markers: row.limit ? row.limit.ticks : []
      pace: row.pace ? row.pace.fraction : -1
    }
    PlainText {
      id: value
      width: Math.max(widestValue.width, implicitWidth)
      anchors.right: parent.right
      anchors.verticalCenter: parent.verticalCenter
      horizontalAlignment: Text.AlignRight
      text: row.reset !== "" ? row.percentText + " · " + row.reset : row.percentText
      color: row.limit && row.limit.percent >= 0.9 ? root.urgent : root.dim
      font.family: root.fontFamily
      font.pixelSize: Style.font.bodySmall
    }
  }

  component EntrySection: Column {
    id: section
    property var entry: null
    property int entryIndex: 0
    readonly property bool multi: !!section.entry && root.countOf(section.entry.providerId) > 1
    readonly property string account: {
      if (!section.entry) return ""
      if (section.multi || section.entry.accountId !== "main") return section.entry.accountLabel
      return ""
    }
    readonly property string pill: section.entry ? root.statusPill(section.entry) : ""
    spacing: Style.space(10)

    Item {
      id: head
      width: parent.width
      implicitHeight: Math.max(mark.height, name.implicitHeight, actions.implicitHeight)

      ProviderMark {
        id: mark
        iconId: section.entry ? section.entry.iconId : "custom"
        anchors.left: parent.left
        anchors.verticalCenter: parent.verticalCenter
      }
      PlainText {
        id: name
        anchors.left: mark.right
        anchors.leftMargin: Style.space(10)
        anchors.verticalCenter: parent.verticalCenter
        text: section.entry ? section.entry.providerName : ""
        color: root.fg
        font.family: root.fontFamily
        font.bold: true
      }
      PlainText {
        id: detail
        anchors.left: name.right
        anchors.leftMargin: Style.space(8)
        anchors.baseline: name.baseline
        width: Math.max(0, Math.min(implicitWidth, actions.x - x - Style.space(8)))
        elide: Text.ElideRight
        text: {
          if (!section.entry) return ""
          var parts = []
          if (section.account !== "") parts.push(section.account)
          if (section.entry.plan !== "") parts.push(section.entry.plan)
          return parts.join(" · ")
        }
        color: root.dim
        font.family: root.fontFamily
        font.pixelSize: Style.font.caption

        HoverHandler { id: detailHover }
        PanelToolTip {
          visible: detailHover.hovered && !!section.entry && section.entry.email !== ""
          text: section.entry ? section.entry.email : ""
        }
      }

      Row {
        id: actions
        anchors.right: parent.right
        anchors.verticalCenter: parent.verticalCenter
        layoutDirection: Qt.RightToLeft
        spacing: Style.space(6)

        PanelActionButton {
          outlined: true
          visible: !!section.entry && section.entry.canLaunch
          iconText: "\u{F07B7}"
          tooltipText: section.entry ? strings.t("launch").arg(Model.sanitizeText(root.displayName(section.entry), 64)) : ""
          foreground: root.fg
          fontFamily: root.fontFamily
          hasCursor: root.cursorOn(section.entryIndex, "launch")
          onHovered: function(isHovered) { if (isHovered) root.pointAt(section.entryIndex, "launch") }
          onClicked: root.launch(section.entry)
        }
        PanelActionButton {
          outlined: true
          visible: !!section.entry && section.entry.canSwitch
          iconText: "\u{F04E1}"
          tooltipText: section.entry ? strings.t("switchTo").arg(Model.sanitizeText(section.account !== "" ? section.account : section.entry.providerName, 48)) : ""
          foreground: root.fg
          fontFamily: root.fontFamily
          hasCursor: root.cursorOn(section.entryIndex, "switch")
          onHovered: function(isHovered) { if (isHovered) root.pointAt(section.entryIndex, "switch") }
          onClicked: root.switchTo(section.entry)
        }
        PlainText {
          visible: !!section.entry && section.entry.active && section.multi
          anchors.verticalCenter: parent.verticalCenter
          text: "\u{F04CE}"
          color: Commons.Color.accent
          font.family: root.fontFamily
          font.pixelSize: Style.font.icon
          HoverHandler { id: activeHover }
          PanelToolTip { visible: activeHover.hovered; text: strings.t("active") }
        }
      }
    }

    PlainText {
      id: pillText
      visible: section.pill !== ""
      width: parent.width
      text: section.pill
      color: !!section.entry && (section.entry.status === "auth_required" || section.entry.status === "unavailable") ? root.urgent : Commons.Color.warning
      font.family: root.fontFamily
      font.pixelSize: Style.font.caption
      font.bold: true
      elide: Text.ElideRight

      HoverHandler { id: pillHover }
      PanelToolTip {
        visible: pillHover.hovered && !!section.entry && section.entry.helpText !== ""
        text: section.entry ? section.entry.helpText : ""
      }
    }

    Column {
      visible: !!section.entry && section.entry.limits.length > 0
      width: parent.width
      spacing: Style.space(10)

      Repeater {
        model: section.entry ? section.entry.limits : []
        LimitRow {
          required property var modelData
          width: section.width
          limit: modelData
          stale: !!section.entry && section.entry.stale
        }
      }
    }

    Item {
      visible: !!section.entry && !!section.entry.balance
      width: parent.width
      implicitHeight: balanceLabel.implicitHeight

      PlainText {
        id: balanceLabel
        text: strings.t("balance")
        color: root.fg
        font.family: root.fontFamily
        font.pixelSize: Style.font.bodySmall
      }
      PlainText {
        anchors.right: parent.right
        text: section.entry && section.entry.balance ? Model.formatMoney(section.entry.balance.remaining, section.entry.balance.currency) : ""
        color: section.entry && section.entry.balance && section.entry.balance.remaining <= 0 ? root.urgent : root.dim
        font.family: root.fontFamily
        font.pixelSize: Style.font.bodySmall
      }
    }

    PlainText {
      visible: !!section.entry && section.entry.limits.length === 0 && !section.entry.balance && section.entry.helpText !== "" && section.pill === ""
      width: parent.width
      text: section.entry ? section.entry.helpText : ""
      color: root.dim
      font.family: root.fontFamily
      font.pixelSize: Style.font.caption
      wrapMode: Text.WordWrap
    }

    PanelSeparator {
      visible: section.entryIndex < root.entries.length - 1
      foreground: root.fg
    }
  }
}
