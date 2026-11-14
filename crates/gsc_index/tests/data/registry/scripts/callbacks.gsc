// Callback registry fixture: one file registers, another calls by the same literal keys.
#namespace callbacks;

function register( group, key, func )
{
	level.callbacks[ group ][ key ] = func;
}

function invoke( group, key, arg )
{
	if ( isdefined( level.callbacks[ group ][ key ] ) )
	{
		self [[ level.callbacks[ group ][ key ] ]]( arg );
	}
}
