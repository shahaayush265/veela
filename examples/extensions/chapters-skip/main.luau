-- Reference Tier B Luau extension: Intro / Chapter Skipper
-- Demonstrates TimelineOverlay markers + contextual OverlayHud button.

local intro_start = 10.0
local intro_end = 95.0
local button_visible = false

local function update_timeline()
    veela.ui.mount("timeline_overlay", {
        type = "timeline_markers",
        segments = {
            {
                start_sec = intro_start,
                end_sec = intro_end,
                label = "Intro",
                token_color = "accent",
            },
        },
    })
end

function on_hook(kind, _path)
    if kind == "on_load" then
        update_timeline()
    end
end

function on_property(path, value)
    if path ~= "playback.time_pos" or type(value) ~= "number" then
        return
    end
    local inside = value >= intro_start and value < intro_end
    if inside and not button_visible then
        button_visible = true
        veela.ui.mount("overlay_hud", {
            type = "button",
            id = "skip-intro",
            label = "Skip Intro",
            variant = "primary",
        })
    elseif not inside and button_visible then
        button_visible = false
        veela.ui.unmount("overlay_hud")
        update_timeline()
    end
end

function on_ui_event(action_id, _payload)
    if action_id == "skip-intro" then
        veela.command("seek", { intro_end })
        button_visible = false
        veela.ui.unmount("overlay_hud")
        update_timeline()
    end
end

update_timeline()
