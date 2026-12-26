import QtQuick
import qs.Commons
import qs.Commons as Commons

// Every label in the plugin is plain text: nothing from the network or a
// file is ever read as markup.
Text {
  textFormat: Text.PlainText
  color: Commons.Color.foreground
  font.family: Style.font.family
  font.pixelSize: Style.font.body
}
