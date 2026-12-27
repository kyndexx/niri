pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Window

Window {
    id: card
    title: "Y900 Display Lab"
    color: "#808080"
    flags: Qt.Window | Qt.FramelessWindowHint
    visibility: Window.FullScreen

    readonly property bool touchRequested: Qt.application.arguments.indexOf("--touch") >= 0
    readonly property bool targetRequested: Qt.application.arguments.indexOf("--target") >= 0
    readonly property bool motionRequested: !touchRequested && Qt.application.arguments.indexOf("--motion") >= 0
    property int touchStep: 0
    readonly property real unit: Math.min(width / 1536, height / 1024)
    readonly property var bars: ["#bfbfbf", "#bfbf00", "#00bfbf", "#00bf00",
                                 "#bf00bf", "#bf0000", "#0000bf", "#000000"]
    property bool announced: false
    property bool exiting: false

    function finish() {
        if (exiting)
            return
        exiting = true
        console.log("Y900_CARD_EXIT")
        Qt.quit()
    }

    // A submitted Qt frame is sufficient to start the test harness. KMS
    // presentation and automatic return are monitored by the session owner.
    onFrameSwapped: {
        if (!announced) {
            announced = true
            console.log("Y900_CARD_READY", touchRequested ? "touch" : motionRequested ? "motion" : "fixed")
            deadline.start()
            if (motionRequested || touchRequested)
                delay.start()
        }
    }

    Shortcut {
        sequence: "Esc"
        onActivated: card.finish()
    }

    Text {
        x: 42 * card.unit
        anchors.verticalCenter: exitButton.verticalCenter
        color: "#121212"
        text: "Y900   /   DISPLAY LAB"
        font.pixelSize: 24 * card.unit
        font.weight: Font.Bold
        font.letterSpacing: 3 * card.unit
    }

    Rectangle {
        id: exitButton
        anchors.right: parent.right
        anchors.rightMargin: 30 * card.unit
        y: 24 * card.unit
        width: 246 * card.unit
        height: 76 * card.unit
        radius: 12 * card.unit
        color: "#141414"
        Text {
            anchors.centerIn: parent
            text: "退出   /   Exit     Esc"
            color: "white"
            font.pixelSize: 23 * card.unit
            font.weight: Font.DemiBold
        }
    }

    Repeater {
        model: 2
        delegate: Item {
            id: half
            required property int index
            readonly property bool onLeft: index === 0
            width: card.width / 2
            height: card.height
            x: index * width

            Text {
                anchors.horizontalCenter: parent.horizontalCenter
                y: 0.138 * parent.height
                text: half.onLeft ? "L    /    左屏" : "R    /    右屏"
                color: "#141414"
                font.pixelSize: 21 * card.unit
                font.weight: Font.DemiBold
            }

            Repeater {
                model: card.bars.length
                delegate: Rectangle {
                    required property int index
                    x: index * width
                    y: 0.19 * half.height
                    width: half.width / card.bars.length
                    height: 0.30 * half.height
                    color: card.bars[half.onLeft ? index : card.bars.length - 1 - index]
                }
            }

            Repeater {
                model: 16
                delegate: Rectangle {
                    required property int index
                    readonly property real shade: (half.onLeft ? index : 15 - index) / 15
                    x: index * width
                    y: 0.49 * half.height
                    width: half.width / 16
                    height: 0.08 * half.height
                    color: Qt.rgba(shade, shade, shade, 1)
                }
            }

            Column {
                visible: !card.targetRequested
                y: 0.65 * half.height
                width: half.width
                spacing: 18 * card.unit
                Text {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    text: half.onLeft ? "图案静止属正常" : "A still pattern is normal"
                    color: "#101010"
                    font.weight: Font.Bold
                    font.pixelSize: 41 * card.unit
                }
                Text {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    text: half.onLeft ? "测试结束后自动返回桌面" : "The desktop returns automatically."
                    color: "#121212"
                    font.pixelSize: 29 * card.unit
                }
                Text {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    text: half.onLeft ? "按 Esc 或点右上角「退出」" : "Press Esc or tap Exit at the top right."
                    color: "#121212"
                    font.pixelSize: 26 * card.unit
                }
                Text {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    text: {
                        if (!card.touchRequested)
                            return half.onLeft ? "请保持静置，无需操作" : "Please leave the screen untouched."
                        if (card.touchStep === 0)
                            return half.onLeft ? "请先别碰屏幕，等待提示" : "Wait for the prompt before touching."
                        if (card.touchStep === 1)
                            return half.onLeft ? "请轻触中央一次，然后静置" : "Tap the center once, then wait."
                        return half.onLeft ? "已收到触摸，请保持静止，稍后自动返回" : "Touch received. Please wait for return."
                    }
                    color: "#080808"
                    font.pixelSize: 27 * card.unit
                    font.weight: Font.Bold
                }
            }
        }
    }

    Timer {
        id: delay
        interval: 12000
        repeat: false
        onTriggered: {
            if (card.touchRequested) {
                card.touchStep = 1
                console.log("Y900_CARD_PROMPT")
            } else {
                console.log("Y900_CARD_MOTION")
                sweep.start()
            }
        }
    }

    Timer {
        id: deadline
        interval: Qt.application.arguments.indexOf("--power") >= 0 ? 350000 : 30000
        repeat: false
        onTriggered: card.finish()
    }

    Rectangle {
        id: motion
        visible: sweep.running
        width: card.width * 0.30
        height: card.height * 0.38
        y: card.height * 0.19
        x: progress * (card.width - width)
        color: "#eeeeee"
        property real progress: 0
        NumberAnimation on progress {
            id: sweep
            running: false
            from: 0
            to: 1
            duration: 3000
            loops: 1
        }
    }

    // Draw one contrasting hairline on either side of the logical seam.
    Rectangle {
        width: 1 / Screen.devicePixelRatio
        height: card.height
        x: card.width / 2 - width
        color: "#161616"
    }
    Rectangle {
        width: 1 / Screen.devicePixelRatio
        height: card.height
        x: card.width / 2
        color: "#f6f6f6"
    }

    Rectangle {
        id: target
        visible: card.targetRequested
        width: 156 * card.unit
        height: width
        radius: width / 2
        x: card.width * 0.29 - radius
        y: card.height * 0.71 - radius
        color: "#ffad42"
        border.color: "#272018"
        border.width: 5 * card.unit
        Text {
            anchors.centerIn: parent
            text: "+"
            color: "#161616"
            font.pixelSize: 98 * card.unit
        }
    }

    Text {
        visible: card.targetRequested
        anchors.horizontalCenter: parent.horizontalCenter
        y: card.height * 0.82
        text: Qt.application.arguments.indexOf("--synthetic") >= 0
              ? "触摸坐标自检中，无需操作，稍后自动返回"
              : "等 6 秒，轻点橙色圆心一次，随后自动返回"
        color: "#151515"
        font.pixelSize: 36 * card.unit
    }

    Rectangle {
        id: marker
        visible: false
        property bool alternate: false
        width: 38 * card.unit
        height: width
        radius: width / 2
        border.width: Math.max(1, Math.round(3 * card.unit))
        border.color: "#111111"
        color: alternate ? "#60ffe0" : "#ffba62"
    }

    Item {
        anchors.fill: parent
        TapHandler {
            onTapped: (point, button) => {
                const p = point.position
                if (p.x >= exitButton.x && p.x <= exitButton.x + exitButton.width
                        && p.y >= exitButton.y && p.y <= exitButton.y + exitButton.height) {
                    card.finish()
                    return
                }
                if (card.targetRequested) {
                    const dx = p.x - target.x - target.radius
                    const dy = p.y - target.y - target.radius
                    console.log(dx * dx + dy * dy <= target.radius * target.radius
                                ? "Y900_CARD_TARGET" : "Y900_CARD_TOUCH")
                    return
                }
                if (card.touchRequested) {
                    if (card.touchStep !== 1)
                        return
                    card.touchStep = 2
                }
                marker.x = Math.max(0, Math.min(card.width - marker.width, p.x - marker.radius))
                marker.y = Math.max(0, Math.min(card.height - marker.height, p.y - marker.radius))
                marker.alternate = !marker.alternate
                marker.visible = true
                console.log("Y900_CARD_TOUCH")
            }
        }
    }
}
