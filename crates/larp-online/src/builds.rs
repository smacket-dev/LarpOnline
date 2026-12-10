//! The builds larp-online knows. Each later milestone adds its offsets here,
//! per build; on a build not listed the mod stays off.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Build {
    pub label: &'static str,
    /// BLAKE3 of the original `game_scarlett_master.exe`, as larp reports it.
    pub blake3: &'static str,
    /// Where the local player's character is: see [`Player`].
    pub player: Player,
    /// The game-thread tick: see [`Tick`].
    pub tick: Tick,
}

/// A call made once per frame on the game thread while in the world: the
/// `e8 rel32` at `call_site` calling `target` (both RVAs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tick {
    pub call_site: u64,
    pub target: u64,
}

/// How to reach the local player's character (a ped) from the title's
/// image. Found by memory scanning (`larp-online-probe`); each chain is
/// `[rva, off1, off2, ..]`: start at `title + rva`, then for each offset
/// read a pointer and add the offset; the last read is the ped. Chains are
/// tried in order and one is accepted only if it ends at an object whose
/// vtable is `ped_vtable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Player {
    pub ped_chains: &'static [&'static [u64]],
    /// RVA of the engine's "set an entity's matrix" (rcx = entity, rdx =
    /// 64 bytes: three rotation rows and the position block): it stores
    /// the matrix at entity +0x50 and marks the entity moved, so physics and
    /// rendering follow.
    pub set_matrix: u64,
    /// The first bytes expected at `set_matrix` (checked before any call).
    pub set_matrix_entry: &'static [u8],
    /// RVA of the ped class's vtable.
    pub ped_vtable: u64,
    /// RVA of the upgraded/rendered dynamic entity vtable (`type = 13`).
    pub ped_render_vtable: u64,
    /// Offset of the ped's world position (three f32) in the ped.
    pub position: u64,
    /// RVA of the pointer to the entity pool (peds and other placed
    /// entities, the player's included): `[storage, stride u32 | capacity
    /// u32, ..]`, a u32 word per slot at +0x28, and at +0x30 the mask a used
    /// slot's word has all bits of.
    pub entity_pool: u64,
    /// RVA of the vtable of a dynamic entity's companion (at entity +0x48,
    /// pointing back at +0x38); the player's ped has one.
    pub companion_vtable: u64,
    /// RVA of the vtable of a physics body (at entity +0x20, pointing back
    /// at +8): its matrix at +0x90 (same layout as the entity's) and linear
    /// velocity at +0xd0 are copied onto the entity by the physics step.
    pub body_vtable: u64,
    /// RVA of `CreatePed(flag_ptr, model_idx, matrix64, pos16)` returning companion.
    pub create_ped: u64,
    pub create_ped_entry: &'static [u8],
    /// Pool globals checked before calling `CreatePed` (`0x99aaff8`, `0xabb6918`).
    pub create_ped_pools: [u64; 2],
    /// Model table slots, slot stride and occupancy bitmap read by the
    /// factory's model lookup.
    pub model_table: [u64; 3],
    /// RVA of `SetPedType(companion, type_id)`.
    pub set_ped_type: u64,
    pub set_ped_type_entry: &'static [u8],
    /// RVA of `SetCompanionPos(companion, pos16)`.
    pub set_comp_pos: u64,
    pub set_comp_pos_entry: &'static [u8],
    /// RVA of `DeletePed(companion)`.
    pub delete_ped: u64,
    pub delete_ped_entry: &'static [u8],
    /// ECS component lookup globals `[stride_u32, slot_table, pools_base]` (`0xabbeecc`, `0xabbeed8`, `0xabbeee8`).
    pub ecs_tables: [u64; 3],
    /// RVA of `CreateVehicle(desc_ptr)` returning vehicle companion.
    pub create_veh: u64,
    pub create_veh_entry: &'static [u8],
    /// RVA of `VehicleCreationDesc::ctor(desc_ptr)` (`0x730` bytes).
    pub veh_desc_ctor: u64,
    pub veh_desc_ctor_entry: &'static [u8],
    /// RVA of `DeleteVehicle(companion, bool)`.
    pub delete_veh: u64,
    pub delete_veh_entry: &'static [u8],
    /// RVA of `ped_attached_to(companion_handle) -> parent_companion`.
    pub ped_attached: u64,
    pub ped_attached_entry: &'static [u8],
    /// RVA of `veh_seat_info(companion_handle) -> seat_component`.
    pub veh_seat_info: u64,
    pub veh_seat_info_entry: &'static [u8],
    /// RVA of `CVehicle` pool pointer (`0xabbe8c8`) and companion pool (`0xabb6918`).
    pub veh_pool: u64,
    pub comp_pool: u64,
    /// RVA of `add_to_world(mgr, comp, desc)` (`0x5ba6e30`).
    pub world_mgr: u64,
    pub add_veh_to_world: u64,
    pub add_veh_to_world_entry: &'static [u8],
    /// RVA of `attach_ped_to_seat(veh_comp, ped_comp, 1, seat, 0) -> err`.
    pub attach_seat: u64,
    pub attach_seat_entry: &'static [u8],
    /// RVA of `snap_veh_seats(veh_comp, seat_or_neg1)`.
    pub snap_seats: u64,
    pub snap_seats_entry: &'static [u8],
    /// RVA of `detach_ped_seat(ped_comp)`.
    pub detach_seat: u64,
    pub detach_seat_entry: &'static [u8],
        /// RVA of `init_veh_seats(veh_comp)` (`0x57c6eb0`).
        pub init_veh_seats: u64,
        pub init_veh_seats_entry: &'static [u8],
        /// RVA of `put_ped_in_vehicle(ped_comp, veh_comp, seat, flags, timer)`.
        pub put_ped_in_vehicle: u64,
        pub put_ped_in_vehicle_entry: &'static [u8],
        /// RVA of `ped_vehicle(ped_handle) -> veh_comp` (`ECS[0x47] + 0x898`).
        pub ped_vehicle: u64,
        pub ped_vehicle_entry: &'static [u8],
        /// RVA of `ped_seat(seat_mgr = si + 0x40, ped_comp) -> seat_idx`.
        pub ped_seat: u64,
        pub ped_seat_entry: &'static [u8],
    /// `XGameSaveCreateUpdate(container, display, out_update)`
    pub save_create_update: u64,
    pub save_create_update_entry: &'static [u8],
    /// `XGameSaveSubmitUpdateAsync(update, async_block)`
    pub save_submit_async: u64,
    pub save_submit_async_entry: &'static [u8],
    /// `XGameSaveDeleteContainerAsync(provider, name, async_block)`
    pub save_delete_async: u64,
    pub save_delete_async_entry: &'static [u8],
    /// RVA of `CClock` global (`+0x18` hour, `+0x1c` minute, `+0x20` second, `+0x28` total_min, `+0x2c` hour_f32)
    /// and mirror struct (`+0x00` hour, `+0x04` minute, `+0x08` second).
    pub clock: u64,
    pub clock_mirror: u64,
    /// RVA of `CWeather` global (`+0x00` u32 count, `+0x38` entries `[0x38]` ptr, `+0x314` next idx, `+0x32c` persist).
    pub weather_state: u64,
    /// RVA of `force_weather(index: u32, flags: u32)`.
    pub force_weather: u64,
    pub force_weather_entry: &'static [u8],
    /// M6: `ped_health_comp(ped_handle)` (`ECS[3][0x18] -> +0x20 -> +0x68 -> +0x40 cur_hp`).
    pub ped_health_comp: u64,
    pub ped_health_comp_entry: &'static [u8],
    /// M6: `ped_weapon_comp(ped_handle)` (`ECS[0x4b]` -> `+0x1410`).
    pub ped_weapon_comp: u64,
    pub ped_weapon_comp_entry: &'static [u8],
    /// M6: `ped_equipped_weapon(wcomp + 0x1410, slot) -> weapon_hash`.
    pub ped_equipped_weapon: u64,
    pub ped_equipped_weapon_entry: &'static [u8],
}

pub const KNOWN: &[Build] = &[Build {
    label: "Xbox Series master",
    blake3: "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
    player: Player {
        ped_chains: &[
            // Confirmed: follows a character switch (2026-12-07).
            &[0x74db168, 0x38],
            &[0x7895a70, 0x20, 0x38],
            &[0x71291f0, 0x10, 0x38],
            &[0x90905b8, 0x28, 0x60],
            &[0xab5a308],
        ],
        set_matrix: 0xdb8cc0,
        // push r15..rbx; sub rsp,28h; vmovups ymm2,[rdx]
        set_matrix_entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0xc5, 0xfc, 0x10, 0x12],
        ped_vtable: 0x651c380,
        ped_render_vtable: 0x6535930,
        position: 0x90,
        entity_pool: 0x9e40a50,
        companion_vtable: 0x62f7170,
        body_vtable: 0x6622660,
        create_ped: 0x2363a00,
        create_ped_entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0x98, 0x01, 0x00, 0x00],
        create_ped_pools: [0x99aaff8, 0xabb6918],
        model_table: [0x76d5c98, 0x76d5ca0, 0x76d5cc0],
        set_ped_type: 0xcdd5b0,
        set_ped_type_entry: &[0xe9, 0x0b, 0x00, 0x00, 0x00, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc],
        set_comp_pos: 0x5cbfaf0,
        set_comp_pos_entry: &[0x56, 0x57, 0x48, 0x83, 0xec, 0x68, 0xc5, 0xf8, 0x28, 0x02, 0x48, 0x8d, 0x54, 0x24, 0x50, 0x31],
        delete_ped: 0x24a6640,
        delete_ped_entry: &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xce, 0xe8, 0x72, 0xd8, 0xeb, 0xff, 0x48, 0x8d],
        ecs_tables: [0xabbeecc, 0xabbeed8, 0xabbeee8],
        create_veh: 0x2363cb0,
        create_veh_entry: &[0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce, 0xe8, 0xd3, 0xff, 0xff, 0xff, 0x84, 0xc0, 0x74],
        veh_desc_ctor: 0x5285ab0,
        veh_desc_ctor_entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x20, 0x31, 0xc0, 0xc5],
        delete_veh: 0x2363d20,
        delete_veh_entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x60, 0x89, 0xd3],
        ped_attached: 0x4e72cf0,
        ped_attached_entry: &[0x48, 0x83, 0xec, 0x28, 0xe8, 0xe7, 0x12, 0xf5, 0xff, 0x48, 0x85, 0xc0, 0x75, 0x07, 0x31, 0xc0],
        veh_seat_info: 0x4eb3780,
        veh_seat_info_entry: &[0xb8, 0x11, 0x05, 0x00, 0x00, 0x48, 0x8d, 0x15, 0x24, 0xbc, 0xd0, 0x05, 0xc4, 0xe2, 0x78, 0xf7],
        veh_pool: 0xabbe8c8,
        comp_pool: 0xabb6918,
        world_mgr: 0x99aad30,
        add_veh_to_world: 0x5ba6e30,
        add_veh_to_world_entry: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x4c, 0x89, 0xc3, 0x49, 0x89, 0xd6, 0x48],
        attach_seat: 0x1b2bcc0,
        attach_seat_entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0x08],
        snap_seats: 0x1b2b700,
        snap_seats_entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0x10, 0x01],
        detach_seat: 0x3867e50,
        detach_seat_entry: &[0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce, 0x8b, 0x89, 0x9c, 0x00, 0x00, 0x00, 0xe8, 0x7d],
        init_veh_seats: 0x57c6eb0,
        init_veh_seats_entry: &[0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce, 0xe8, 0xd3, 0xe2, 0xab, 0xff, 0x3c, 0x02, 0x75],
        put_ped_in_vehicle: 0x78f400,
        put_ped_in_vehicle_entry: &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x48, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x30, 0xc5, 0xfa],
        ped_vehicle: 0x4dd7510,
        ped_vehicle_entry: &[0x48, 0x83, 0xec, 0x28, 0xe8, 0x27, 0x00, 0x00, 0x00, 0x48, 0x85, 0xc0, 0x74, 0x0f, 0xf6, 0x40],
        ped_seat: 0x50e1d80,
        ped_seat_entry: &[0x56, 0x57, 0x55, 0x53, 0x44, 0x0f, 0xb6, 0x49, 0x02, 0xb8, 0xff, 0xff, 0xff, 0xff, 0x45, 0x84],
        save_create_update: 0x55dfa60,
        save_create_update_entry: &[0x48, 0x8b, 0xc4, 0x57, 0x48, 0x83, 0xec, 0x40, 0x48, 0xc7, 0x40, 0xe8, 0xfe, 0xff, 0xff, 0xff],
        save_submit_async: 0x55dfc04,
        save_submit_async_entry: &[0x48, 0x8b, 0xc4, 0x57, 0x48, 0x83, 0xec, 0x30, 0x48, 0xc7, 0x40, 0xe8, 0xfe, 0xff, 0xff, 0xff],
        save_delete_async: 0x55df48c,
        save_delete_async_entry: &[0x48, 0x8b, 0xc4, 0x57, 0x48, 0x83, 0xec, 0x40, 0x48, 0xc7, 0x40, 0xe8, 0xfe, 0xff, 0xff, 0xff],
        clock: 0x74df880,
        clock_mirror: 0xab5cdd0,
        weather_state: 0xab45e80,
        force_weather: 0x2371e60,
        force_weather_entry: &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x39, 0x0d, 0x14, 0x40, 0x7d, 0x08, 0x76, 0x4f, 0x89, 0xd6],
        ped_health_comp: 0x4db7b80,
        ped_health_comp_entry: &[0xb8, 0x11, 0x05, 0x00, 0x00, 0x48, 0x8d, 0x15, 0x24, 0x78, 0xe0, 0x05, 0xc4, 0xe2, 0x78, 0xf7],
        ped_weapon_comp: 0x4f3a1d0,
        ped_weapon_comp_entry: &[0x89, 0xc8, 0x25, 0x00, 0x00, 0x3e, 0x00, 0x3d, 0x00, 0x00, 0x06, 0x00, 0x75, 0x3a, 0x81, 0xe1],
        ped_equipped_weapon: 0xc173e0,
        ped_equipped_weapon_entry: &[0x48, 0x83, 0xec, 0x28, 0xe8, 0x17, 0x00, 0x00, 0x00, 0x48, 0x89, 0xc1, 0x31, 0xc0, 0x48, 0x85],
    },
    // The game state machine's dispatcher calling the in-world state's update.
    tick: Tick { call_site: 0x53ec03b, target: 0x812620 },
}];

/// The build whose hash starts with `prefix` (16 hex digits, any case).
pub fn identify(prefix: &str) -> Option<&'static Build> {
    if prefix.len() != 16 {
        return None;
    }
    KNOWN
        .iter()
        .find(|b| b.blake3[..16].eq_ignore_ascii_case(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_prefix() {
        assert_eq!(identify("B99F876B74D4A77F").map(|b| b.label), Some("Xbox Series master"));
        assert_eq!(identify("0000000000000000"), None);
        assert_eq!(identify("b99f"), None);
    }
}
