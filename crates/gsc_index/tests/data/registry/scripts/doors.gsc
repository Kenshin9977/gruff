#using scripts\callbacks;

#namespace doors;

function autoexec init()
{
	callbacks::register( #"doors", #"open", &on_open );
	callbacks::register( #"doors", #"close", &on_close );
	callbacks::register( #"doors", "open", &on_open_string );
	callbacks::register( level.group, #"open", &on_dynamic );
}

function on_open( door )
{
}

function on_close( door )
{
}

function on_open_string( door )
{
}

function on_dynamic( door )
{
}
