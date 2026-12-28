package dev.notune.transcribe;

final class KeyboardReturnPolicy {
    private KeyboardReturnPolicy() { }

    enum InsertionResult {
        ACCEPTED,
        NOT_SENT,
        POSSIBLY_SENT
    }

    static boolean shouldSwitch(boolean manuallyRequested, boolean automaticEnabled,
                                boolean insertionAccepted) {
        return manuallyRequested || automaticEnabled && insertionAccepted;
    }

    static InsertionResult classifyInsertion(boolean commitReturned, boolean commitThrew,
                                              EditorSnapshot before, EditorSnapshot after,
                                              String inserted) {
        if (commitThrew) return InsertionResult.POSSIBLY_SENT;
        if (!commitReturned) return InsertionResult.NOT_SENT;
        if (before != null && after != null && after.isKnownMismatchFrom(before, inserted)) {
            return InsertionResult.POSSIBLY_SENT;
        }
        return InsertionResult.ACCEPTED;
    }

    static boolean shouldAutoReplay(InsertionResult result) {
        return result == InsertionResult.NOT_SENT;
    }

    /**
     * When select_transcription left our own dictation selected and the user
     * dictates again (including browsers like Firefox that emit cursor-only
     * updates before restoring selection), collapse to the end of our own
     * selection so the previous dictation is preserved instead of overwritten.
     * Returns the collapse offset (>= 0), or -1 if the selection is not ours.
     */
    static int autoSelectionCollapseTarget(EditorSnapshot before,
                                           int lastAutoStart, int lastAutoEnd) {
        if (before == null || !before.hasValidSelection()) return -1;
        if (lastAutoStart < 0 || lastAutoEnd <= lastAutoStart) return -1;
        int selMin = before.startOffset + Math.min(before.selectionStart, before.selectionEnd);
        int selMax = before.startOffset + Math.max(before.selectionStart, before.selectionEnd);
        if (selMin == lastAutoStart && selMax == lastAutoEnd) {
            return selMax;
        }
        return -1;
    }

    /**
     * Counts how many characters before the cursor span {@code wordSteps}
     * words (each step skips trailing whitespace, then one contiguous run of
     * non-whitespace characters). Used by the backspace slide-left gesture.
     */
    static int wordsStartBefore(CharSequence textBefore, int wordSteps) {
        if (textBefore == null || textBefore.length() == 0 || wordSteps <= 0) return 0;
        int idx = textBefore.length();
        for (int step = 0; step < wordSteps && idx > 0; step++) {
            while (idx > 0 && Character.isWhitespace(textBefore.charAt(idx - 1))) {
                idx--;
            }
            while (idx > 0 && !Character.isWhitespace(textBefore.charAt(idx - 1))) {
                idx--;
            }
        }
        return textBefore.length() - idx;
    }

    static final class EditorSnapshot {
        final String text;
        final int startOffset;
        final int selectionStart;
        final int selectionEnd;

        EditorSnapshot(String text, int startOffset, int selectionStart, int selectionEnd) {
            this.text = text;
            this.startOffset = startOffset;
            this.selectionStart = selectionStart;
            this.selectionEnd = selectionEnd;
        }

        boolean isExactCommitOf(EditorSnapshot before, String inserted) {
            if (!isComparableTo(before)) return false;
            int start = Math.min(before.selectionStart, before.selectionEnd);
            int end = Math.max(before.selectionStart, before.selectionEnd);
            String expected = before.text.substring(0, start) + inserted
                    + before.text.substring(end);
            int cursor = start + inserted.length();
            return expected.equals(text)
                    && selectionStart == cursor && selectionEnd == cursor;
        }

        boolean isKnownMismatchFrom(EditorSnapshot before, String inserted) {
            return isComparableTo(before) && !isExactCommitOf(before, inserted);
        }

        boolean isComparableTo(EditorSnapshot before) {
            return before != null && startOffset == before.startOffset
                    && hasValidSelection() && before.hasValidSelection();
        }

        boolean hasValidSelection() {
            int start = Math.min(selectionStart, selectionEnd);
            int end = Math.max(selectionStart, selectionEnd);
            return start >= 0 && end <= text.length();
        }

        int globalSelectionStart() {
            return startOffset + selectionStart;
        }
    }
}
