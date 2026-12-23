-- Reference Tier B Luau extension: Live .glsl Shader & //!PARAM Switcher

local function render_badge(active_count)
    if active_count > 0 then
        veela.ui.mount("top_bar_badge", {
            type = "badge",
            label = "GLSL " .. tostring(active_count),
            token_color = "accent",
        })
    else
        veela.ui.unmount("top_bar_badge")
    end
end

function on_ui_event(action_id, payload)
    if action_id == "toggle-shader" then
        veela.command("shader.toggle", { payload })
    end
end

render_badge(0)
