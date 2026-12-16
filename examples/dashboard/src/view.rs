use crate::World;

fn title() -> &'static str {
    "Sound"
}

fn pages() -> Vec<&'static str> {
    vec![
        "settings",
        "settings/audio",
        "settings/audio/device",
        "help",
    ]
}

pub fn draw(world: &mut World) -> String {
    world.menu.reconcile(&pages(), None);
    let volume = *world.fields.with("volume", || 50_u8);
    format!(
        "{}  x={}  page={}  volume={}  pid={}",
        title(),
        world.position,
        world.menu.path(),
        volume,
        std::process::id()
    )
}
