/*
 * Part of the rust_os port of WebKit (rust_os docs/BROWSER.md), under the BSD 2-clause license.
 */

#include "config.h"
#include "WebPage.h"

#include "EditorState.h"
#include <WebCore/Editor.h>
#include <WebCore/EventNames.h>
#include <WebCore/KeyboardEvent.h>
#include <WebCore/LocalFrameInlines.h>
#include <WebCore/NodeDocument.h>
#include <WebCore/PlatformKeyboardEvent.h>
#include <WebCore/PointerCharacteristics.h>
#include <WebCore/Settings.h>
#include <WebCore/UserAgent.h>
#include <WebCore/WindowsKeyboardCodes.h>

namespace WebKit {
using namespace WebCore;

void WebPage::platformInitialize(const WebPageCreationParameters&)
{
}

void WebPage::platformReinitializeAccessibilityToken()
{
}

void WebPage::platformDetach()
{
}

bool WebPage::platformCanHandleRequest(const ResourceRequest&)
{
    return false;
}

String WebPage::platformUserAgent(const URL& url) const
{
    if (url.isNull() || !m_page->settings().needsSiteSpecificQuirks())
        return emptyString();
    return WebCore::standardUserAgentForURL(url);
}

bool WebPage::hoverSupportedByPrimaryPointingDevice() const
{
    return true;
}

bool WebPage::hoverSupportedByAnyAvailablePointingDevice() const
{
    return true;
}

std::optional<PointerCharacteristics> WebPage::pointerCharacteristicsOfPrimaryPointingDevice() const
{
    return PointerCharacteristics::Fine;
}

OptionSet<PointerCharacteristics> WebPage::pointerCharacteristicsOfAllAvailablePointingDevices() const
{
    return PointerCharacteristics::Fine;
}

void WebPage::getPlatformEditorState(LocalFrame&, EditorState&) const
{
}

// The editor command of a key press in an editable field, if it has one.
static ASCIILiteral editorCommand(const KeyboardEvent& event)
{
    bool shift = event.shiftKey();
    bool control = event.ctrlKey();
    if (event.altKey())
        return { };
    if (event.type() == eventNames().keypressEvent) {
        if (control)
            return { };
        if (event.charCode() == '\r')
            return "InsertNewline"_s;
        if (event.charCode() == '\t')
            return shift ? "InsertBacktab"_s : "InsertTab"_s;
        return { };
    }
    switch (event.keyCode()) {
    case VK_LEFT:
        if (control)
            return shift ? "MoveWordLeftAndModifySelection"_s : "MoveWordLeft"_s;
        return shift ? "MoveLeftAndModifySelection"_s : "MoveLeft"_s;
    case VK_RIGHT:
        if (control)
            return shift ? "MoveWordRightAndModifySelection"_s : "MoveWordRight"_s;
        return shift ? "MoveRightAndModifySelection"_s : "MoveRight"_s;
    case VK_UP:
        return shift ? "MoveUpAndModifySelection"_s : "MoveUp"_s;
    case VK_DOWN:
        return shift ? "MoveDownAndModifySelection"_s : "MoveDown"_s;
    case VK_PRIOR:
        return shift ? "MovePageUpAndModifySelection"_s : "MovePageUp"_s;
    case VK_NEXT:
        return shift ? "MovePageDownAndModifySelection"_s : "MovePageDown"_s;
    case VK_HOME:
        if (control)
            return shift ? "MoveToBeginningOfDocumentAndModifySelection"_s : "MoveToBeginningOfDocument"_s;
        return shift ? "MoveToBeginningOfLineAndModifySelection"_s : "MoveToBeginningOfLine"_s;
    case VK_END:
        if (control)
            return shift ? "MoveToEndOfDocumentAndModifySelection"_s : "MoveToEndOfDocument"_s;
        return shift ? "MoveToEndOfLineAndModifySelection"_s : "MoveToEndOfLine"_s;
    case VK_BACK:
        return control ? "DeleteWordBackward"_s : "DeleteBackward"_s;
    case VK_DELETE:
        return control ? "DeleteWordForward"_s : "DeleteForward"_s;
    case VK_TAB:
        return shift ? "InsertBacktab"_s : "InsertTab"_s;
    case VK_RETURN:
        return "InsertNewline"_s;
    case VK_ESCAPE:
        return "Cancel"_s;
    case 'A':
        return control ? "SelectAll"_s : ASCIILiteral { };
    case 'C':
        return control ? "Copy"_s : ASCIILiteral { };
    case 'V':
        return control ? "Paste"_s : ASCIILiteral { };
    case 'X':
        return control ? "Cut"_s : ASCIILiteral { };
    case 'Z':
        return control ? (shift ? "Redo"_s : "Undo"_s) : ASCIILiteral { };
    default:
        return { };
    }
}

bool WebPage::handleEditingKeyboardEvent(KeyboardEvent& event)
{
    RefPtr target = dynamicDowncast<Node>(event.target());
    if (!target)
        return false;
    RefPtr frame = target->document().frame();
    auto* keyEvent = event.underlyingPlatformEvent();
    if (!frame || !keyEvent || keyEvent->isSystemKey())
        return false;
    if (event.type() != eventNames().keydownEvent && event.type() != eventNames().keypressEvent)
        return false;

    auto name = editorCommand(event);
    auto command = frame->editor().command(String { name });

    // At key down, commands that insert text wait for the key press: the page may still
    // refuse it.
    if (keyEvent->type() == PlatformEvent::Type::RawKeyDown)
        return !name.isNull() && !command.isTextInsertion() && command.execute(&event);

    if (!name.isNull() && command.execute(&event))
        return true;

    // A key press that types a character.
    if (event.charCode() < ' ' || event.ctrlKey())
        return false;
    return frame->editor().insertText(keyEvent->text(), &event);
}

} // namespace WebKit
