#!/bin/sh
set -eu
: "${VIEWER_STAGE:?Run scripts/package.py to prepare the viewer}"
contents="$TARGET_BUILD_DIR/$CONTENTS_FOLDER_PATH"
mkdir -p "$contents/MacOS"
install -m 755 "$VIEWER_STAGE/$EXECUTABLE_NAME" "$contents/MacOS/$EXECUTABLE_NAME"
ditto --norsrc --noextattr --noqtn "$VIEWER_STAGE/Resources" "$contents/Resources"
