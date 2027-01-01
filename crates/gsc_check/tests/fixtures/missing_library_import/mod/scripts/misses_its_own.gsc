#using scripts\game_main;
#using scripts\not_in_the_mod;

#namespace misses_its_own;

function main()
{
	game_main::start();
	nobody_defines_this();   // fine: may be defined in the missing file
}
