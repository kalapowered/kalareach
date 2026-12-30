// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.terminal;

import java.util.List;
import kotlinx.coroutines.flow.StateFlow;
import org.connectbot.terminal.TerminalEmulator;
import org.connectbot.terminal.TerminalEmulatorImpl;
import org.connectbot.terminal.TerminalLine;
import org.connectbot.terminal.TerminalSnapshot;

/**
 * The line the cursor is on, what it says, and which screen is in front. The terminal library has no public way to
 * say them; Java can read what Kotlin keeps inside the library, and a change to it then fails the
 * build instead of the app.
 */
final class Cursor {
    static int row(TerminalEmulator emulator) {
        return ((TerminalEmulatorImpl) emulator).getSnapshot$lib().getValue().getCursorRow();
    }

    /** What the line with the cursor on it says, from the row where it began. */
    static String line(TerminalEmulator emulator) {
        TerminalSnapshot now = ((TerminalEmulatorImpl) emulator).getSnapshot$lib().getValue();
        List<TerminalLine> lines = now.getLines();
        int at = now.getCursorRow();
        if (at < 0 || at >= lines.size()) return "";
        int from = at;
        while (from > 0 && lines.get(from - 1).getSoftWrapped()) from--;
        StringBuilder text = new StringBuilder();
        for (int row = from; row <= at; row++) text.append(lines.get(row).getText());
        return text.toString();
    }

    /** Whether a program that draws the whole screen, such as an editor or a pager, is in front. */
    static boolean fullScreen(TerminalEmulator emulator) {
        return ((TerminalEmulatorImpl) emulator).getSnapshot$lib().getValue().getAlternateScreen();
    }

    /** Changes whenever what the terminal shows does. */
    static StateFlow<?> screens(TerminalEmulator emulator) {
        return ((TerminalEmulatorImpl) emulator).getSnapshot$lib();
    }
}
